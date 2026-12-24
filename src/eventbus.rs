//! In-process broadcast event bus for pushing live events to dashboard clients.
//!
//! This is shared infrastructure consumed by both the HTTP/WebSocket server
//! layer (`crate::server::ws`, which owns the axum upgrade handler) and
//! background services (`crate::services::*`). It lives at
//! the crate root — below both `server` and `services` in the dependency graph —
//! so services can emit events without reaching up into `crate::server`
//! (#3037 service→server backflow removal). The axum `ws_handler`/`handle_socket`
//! that consume these primitives remain in `crate::server::ws`.

use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::sync::{
    Arc, Mutex as StdMutex, OnceLock,
    atomic::{AtomicU64, Ordering},
};
use tokio::sync::{Mutex, broadcast};

/// Shared broadcast sender for pushing events to all connected WS clients.
pub type BroadcastTx = Arc<BroadcastBus>;

/// Buffer for batched events — groups events by key, flushes periodically.
pub type BatchBuffer = Arc<Mutex<HashMap<String, PendingEvent>>>;

const BROADCAST_HISTORY_LIMIT: usize = 256;

pub const DASHBOARD_RESYNC: &str = "dashboard_resync";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResyncReason {
    ClientLagged,
    HistoryGap,
    ServerRestarted,
    ListenerReconnected,
}

pub struct Replay {
    pub missed: Option<ResyncReason>,
    pub events: Vec<Arc<BroadcastEvent>>,
}

#[derive(Debug)]
pub struct BroadcastEvent {
    pub id: String,
    pub event: String,
    pub data: serde_json::Value,
    ws_message: OnceLock<String>,
}

impl BroadcastEvent {
    pub fn as_ws_message(&self) -> &str {
        #[derive(Serialize)]
        struct Envelope<'a> {
            data: &'a serde_json::Value,
            id: &'a str,
            #[serde(rename = "type")]
            event: &'a str,
        }

        self.ws_message.get_or_init(|| {
            serde_json::to_string(&Envelope {
                data: &self.data,
                id: &self.id,
                event: &self.event,
            })
            .expect("JSON event envelope is serializable")
        })
    }
}

#[derive(Clone, Debug)]
pub struct PendingEvent {
    event: String,
    data: serde_json::Value,
}

pub struct BroadcastBus {
    tx: broadcast::Sender<Arc<BroadcastEvent>>,
    history: StdMutex<VecDeque<Arc<BroadcastEvent>>>,
    /// Random per-process token prefixed to every event id, so a cursor saved
    /// before a restart is never compared numerically with the new sequence.
    incarnation: String,
    next_event_id: AtomicU64,
}

impl BroadcastBus {
    fn new() -> Self {
        let (tx, _) = broadcast::channel::<Arc<BroadcastEvent>>(256);
        Self {
            tx,
            history: StdMutex::new(VecDeque::with_capacity(BROADCAST_HISTORY_LIMIT)),
            incarnation: format!("{:016x}", rand::random::<u64>()),
            next_event_id: AtomicU64::new(1),
        }
    }

    /// Id assignment, history append and broadcast share one critical section so
    /// history and live delivery always follow id order under concurrent publishers.
    fn send(&self, event: &str, data: serde_json::Value) -> Arc<BroadcastEvent> {
        let mut history = self
            .history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let envelope = Arc::new(BroadcastEvent {
            id: format!(
                "{}-{}",
                self.incarnation,
                self.next_event_id.fetch_add(1, Ordering::Relaxed)
            ),
            event: event.to_string(),
            data,
            ws_message: OnceLock::new(),
        });
        if history.len() >= BROADCAST_HISTORY_LIMIT {
            history.pop_front();
        }
        history.push_back(Arc::clone(&envelope));
        let _ = self.tx.send(Arc::clone(&envelope));
        envelope
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<BroadcastEvent>> {
        self.tx.subscribe()
    }

    /// Events after `last_event_id`. A cursor from another incarnation (or the
    /// legacy bare-number form) replays the whole retained history instead.
    pub fn replay_since(&self, last_event_id: &str) -> Replay {
        let last_seen = self.sequence_of(last_event_id);
        let history = self
            .history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let oldest = history
            .front()
            .and_then(|event| self.sequence_of(&event.id));
        let missed = match (last_seen, oldest) {
            (None, _) => Some(ResyncReason::ServerRestarted),
            (Some(seen), Some(oldest)) if seen < oldest - 1 => Some(ResyncReason::HistoryGap),
            _ => None,
        };
        let events = history
            .iter()
            .filter(|event| last_seen.is_none_or(|seen| self.sequence_of(&event.id) > Some(seen)))
            .cloned()
            .collect();
        Replay { missed, events }
    }

    /// Sequence number of an id minted by this incarnation, `None` otherwise.
    fn sequence_of(&self, event_id: &str) -> Option<u64> {
        let (incarnation, sequence) = event_id.rsplit_once('-')?;
        if incarnation != self.incarnation {
            return None;
        }
        sequence.parse().ok()
    }
}

pub fn new_broadcast() -> BroadcastTx {
    Arc::new(BroadcastBus::new())
}

/// Immediately emit an event to all connected WebSocket clients.
pub fn emit_event(tx: &BroadcastTx, event_name: &str, payload: serde_json::Value) {
    tx.send(event_name, payload);
}

/// Queue a batched event — deduplicates by key, flushed periodically.
pub fn emit_batched_event(
    buffer: &BatchBuffer,
    event_name: &str,
    key: impl Into<String>,
    payload: serde_json::Value,
) {
    let key = key.into();
    let event_name = event_name.to_string();
    let buffer = buffer.clone();
    tokio::spawn(async move {
        buffer.lock().await.insert(
            key,
            PendingEvent {
                event: event_name,
                data: payload,
            },
        );
    });
}

/// Spawn background flusher that drains batch buffer every 200ms.
pub fn spawn_batch_flusher(tx: BroadcastTx) -> BatchBuffer {
    let buffer: BatchBuffer = Arc::new(Mutex::new(HashMap::new()));
    let flush_buffer = buffer.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(200));
        loop {
            interval.tick().await;
            let mut buf = flush_buffer.lock().await;
            if buf.is_empty() {
                continue;
            }
            for (_key, pending) in buf.drain() {
                tx.send(&pending.event, pending.data);
            }
        }
    });
    buffer
}

#[cfg(test)]
mod replay_incarnation_tests {
    use super::{Arc, BROADCAST_HISTORY_LIMIT, BroadcastBus, BroadcastEvent};
    use crate::test_support::wait::{WAIT_CAP, join_within};
    use serde_json::json;
    use tokio::sync::broadcast::error::RecvError;

    const PUBLISHERS: usize = 8;
    const EVENTS_PER_PUBLISHER: usize = 2_000;

    fn ids(events: &[Arc<BroadcastEvent>]) -> Vec<String> {
        events.iter().map(|event| event.id.clone()).collect()
    }

    fn sequence(id: &str) -> u64 {
        id.rsplit('-')
            .next()
            .and_then(|tail| tail.parse().ok())
            .expect("event id ends in a sequence number")
    }

    fn publish_concurrently(bus: &BroadcastBus) {
        std::thread::scope(|scope| {
            for publisher in 0..PUBLISHERS {
                scope.spawn(move || {
                    for n in 0..EVENTS_PER_PUBLISHER {
                        bus.send("concurrent", json!({ "publisher": publisher, "n": n }));
                    }
                });
            }
        });
    }

    /// Live subscribers must see ids in increasing order even when publishers race,
    /// otherwise the dashboard's saved cursor can move backwards.
    #[test]
    fn concurrent_publishers_deliver_live_events_in_id_order() {
        let bus = BroadcastBus::new();
        let mut rx = bus.subscribe();
        let observer = std::thread::spawn(move || {
            let mut seen = Vec::new();
            loop {
                match rx.blocking_recv() {
                    Ok(event) if event.event == "done" => break,
                    Ok(event) => seen.push(sequence(&event.id)),
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => break,
                }
            }
            seen
        });

        publish_concurrently(&bus);
        bus.send("done", json!({}));
        let seen = join_within(observer, WAIT_CAP);

        assert!(!seen.is_empty());
        let inversions = seen.windows(2).filter(|pair| pair[0] >= pair[1]).count();
        assert_eq!(
            inversions, 0,
            "live delivery went backwards {inversions} times"
        );
    }

    /// A client that saw history up to some event must get back exactly the events
    /// delivered after it: no duplicates of earlier deliveries, nothing skipped.
    #[test]
    fn same_incarnation_cursor_replays_exactly_the_events_delivered_after_it() {
        let bus = BroadcastBus::new();
        publish_concurrently(&bus);
        let delivered: Vec<String> = bus
            .history
            .lock()
            .expect("history")
            .iter()
            .map(|event| event.id.clone())
            .collect();

        assert_eq!(delivered.len(), BROADCAST_HISTORY_LIMIT);
        for (index, cursor) in delivered.iter().enumerate() {
            assert_eq!(
                ids(&bus.replay_since(cursor).events),
                delivered[index + 1..].to_vec(),
                "replay after cursor {cursor} at history index {index}"
            );
        }
    }

    /// A cursor saved before a restart must not hide the new process's events,
    /// even when the old cursor is numerically ahead of the new ids.
    #[test]
    fn cursor_from_previous_process_replays_new_process_history() {
        let previous = BroadcastBus::new();
        let mut cursor = String::new();
        for n in 0..5 {
            cursor = previous
                .send("before_restart", json!({ "n": n }))
                .id
                .clone();
        }

        let restarted = BroadcastBus::new();
        let emitted: Vec<String> = (0..3)
            .map(|n| {
                restarted
                    .send("after_restart", json!({ "n": n }))
                    .id
                    .clone()
            })
            .collect();

        assert_eq!(ids(&restarted.replay_since(&cursor).events), emitted);
        // Tabs open across the upgrade still hold a bare numeric cursor.
        assert_eq!(ids(&restarted.replay_since("10000").events), emitted);
    }

    #[test]
    fn subscribers_and_overlapping_replay_share_one_event_with_unchanged_wire_fields() {
        let bus = BroadcastBus::new();
        let cursor = bus.send("previous", json!(null));
        let mut first = bus.subscribe();
        let mut second = bus.subscribe();
        let payload = json!({"nested": [{"text": "a\nb", "values": [true, null, 3]}]});
        let published = bus.send("change", payload.clone());
        let live_first = first.try_recv().expect("first live event");
        let live_second = second.try_recv().expect("second live event");
        let replay = bus.replay_since(&cursor.id).events;

        assert_eq!(replay.len(), 1);
        assert!(Arc::ptr_eq(&published, &live_first));
        assert!(Arc::ptr_eq(&live_first, &live_second));
        assert!(Arc::ptr_eq(&live_first, &replay[0]));
        let frame: serde_json::Value =
            serde_json::from_str(replay[0].as_ws_message()).expect("valid event frame");
        assert_eq!(
            frame,
            json!({"id": published.id, "type": "change", "data": payload})
        );
    }

    /// Reconnecting to the same process still replays only events after the cursor.
    #[test]
    fn cursor_from_same_process_replays_only_newer_events() {
        let bus = BroadcastBus::new();
        let emitted: Vec<String> = (0..4)
            .map(|n| bus.send("live", json!({ "n": n })).id.clone())
            .collect();

        assert_eq!(
            ids(&bus.replay_since(&emitted[1]).events),
            emitted[2..].to_vec()
        );
        assert!(bus.replay_since(&emitted[3]).events.is_empty());
    }
}
