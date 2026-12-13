//! A detached restart keeps owner delivery excluded until its result is remembered.
#![cfg(unix)]
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, LazyLock, Mutex};

use crate::services::discord::{ChannelId, SharedData};
use crate::services::turn_orchestrator::restart_operation::Operation;

type Key = (String, u64);
#[derive(Default)]
struct Active {
    restart: Option<Arc<std::time::Instant>>,
    replay: bool,
}

static ACTIVE: LazyLock<Mutex<HashMap<Key, Active>>> = LazyLock::new(Default::default);
/// A restart holding the channel longer than this is logged; it is never released by force.
const SLOW: std::time::Duration = std::time::Duration::from_secs(120);
static COMPLETED: LazyLock<Mutex<HashMap<Operation, String>>> = LazyLock::new(Default::default);
static CHANGED: LazyLock<tokio::sync::Notify> = LazyLock::new(Default::default);

pub fn completed(operation: &Operation) -> Option<String> {
    COMPLETED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(operation)
        .cloned()
}

pub fn remember(operation: &Operation, response: String) {
    COMPLETED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(operation.clone())
        .or_insert(response);
}

/// A new process remembers nothing: only the owner's durable ticket still names the operation.
#[cfg(any(test, feature = "test-support"))]
pub fn forget_for_tests(operation: &Operation) {
    COMPLETED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(operation);
}

pub async fn wait_completed(operation: &Operation) -> Option<String> {
    let key = (operation.namespace().into(), operation.channel());
    // Later restarts must not extend a waiter past the gate it first observed.
    let mut observed = None;
    loop {
        let notified = CHANGED.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let active = {
            let active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(response) = completed(operation) {
                return Some(response);
            }
            let current = active.get(&key)?.restart.as_ref()?;
            let first = observed.get_or_insert_with(|| current.clone());
            Arc::ptr_eq(first, current)
        };
        if !active {
            return None;
        }
        notified.await;
    }
}

pub struct Gate {
    key: Key,
    shared: Arc<SharedData>,
    channel: ChannelId,
}

impl Gate {
    pub fn begin(shared: &Arc<SharedData>, channel: ChannelId) -> Result<Self, String> {
        let key = (
            format!("{}/{}", shared.provider.as_str(), shared.token_hash),
            channel.get(),
        );
        {
            let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
            let entry = active.entry(key.clone()).or_default();
            if entry.restart.is_some() {
                return Err("restart_busy".into());
            }
            entry.restart = Some(Arc::new(std::time::Instant::now()));
        }
        Ok(Self {
            key,
            shared: shared.clone(),
            channel,
        })
    }
}

/// How long the channel's running restart has held its gate, logged once it is slow.
pub fn held(shared: &SharedData, channel: ChannelId) -> Option<std::time::Duration> {
    let key = (
        format!("{}/{}", shared.provider.as_str(), shared.token_hash),
        channel.get(),
    );
    let active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    let held = active.get(&key)?.restart.as_ref()?.elapsed();
    if held > SLOW {
        tracing::warn!(
            channel_id = channel.get(),
            held_secs = held.as_secs(),
            "restart gate held long"
        );
    }
    Some(held)
}

impl Drop for Gate {
    fn drop(&mut self) {
        let (began, wake) = {
            let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
            let Some(entry) = active.get_mut(&self.key) else {
                return;
            };
            let began = entry.restart.take();
            let wake = !entry.replay;
            if wake {
                active.remove(&self.key);
            }
            (began, wake)
        };
        if let Some(held) = began
            .map(|began| began.elapsed())
            .filter(|held| *held > SLOW)
        {
            let (channel_id, held_secs) = (self.channel.get(), held.as_secs());
            tracing::warn!(
                channel_id,
                held_secs,
                "restart gate released after a long hold"
            );
        }
        CHANGED.notify_waiters();
        if wake {
            (self.shared.router_ports.owner_wake)(&self.shared, self.channel);
        }
    }
}

pub fn update_replay(shared: &Arc<SharedData>, boot: bool, held: &BTreeSet<u64>) {
    let namespace = format!("{}/{}", shared.provider.as_str(), shared.token_hash);
    let released = {
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        if boot {
            for &channel in held {
                active
                    .entry((namespace.clone(), channel))
                    .or_default()
                    .replay = true;
            }
        }
        active
            .extract_if(|(key, channel), entry| {
                if key != &namespace || !entry.replay || held.contains(channel) {
                    return false;
                }
                entry.replay = false;
                entry.restart.is_none()
            })
            .collect::<Vec<_>>()
    };
    for ((_, channel), _) in released {
        (shared.router_ports.owner_wake)(shared, ChannelId::new(channel));
    }
}

pub fn inflight(provider: &str, token: &str, channel: u64) -> bool {
    ACTIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(&(format!("{provider}/{token}"), channel))
}
