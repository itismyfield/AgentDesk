use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use tokio::time::Instant;

use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::store::ledger::LedgerState;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnInfo {
    pub(super) cancelled_notice: Option<String>,
    pub source: Option<SourceId>,
    pub offset: u64,
    pub started: Option<DateTime<Utc>>,
    pub(super) claude_channel: Option<u64>,
    pub(super) session_id: Option<String>,
    pub(super) used: Option<u128>,
    pub(super) context_window: Option<u64>,
    pub(super) model: Option<String>,
    pub(super) effort: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChannelProgress {
    pub debt: usize,
    pub unsealed: bool,
    pub serial: u64,
    pub notice_pending: NoticePendingProgress,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NoticePendingProgress {
    pub count: usize,
    pub oldest_since: Option<Instant>,
}

pub(super) fn position(
    owed: usize,
    retry: bool,
    ledger: &LedgerState,
    unsealed: bool,
    notice_pending: NoticePendingProgress,
) -> ChannelProgress {
    let open = usize::from(ledger.unresolved().is_some());
    ChannelProgress {
        debt: owed + usize::from(retry) + open,
        unsealed,
        serial: ledger.next_serial(),
        notice_pending,
    }
}

pub type StopCount = std::sync::Arc<Mutex<usize>>;

#[derive(Default)]
struct Published {
    progress: Option<(u64, ChannelProgress)>,
    stop: Option<(String, StopCount)>,
}

type Board = Mutex<HashMap<u64, Published>>;
static BOARD: std::sync::LazyLock<Board> = std::sync::LazyLock::new(Board::default);

static NEXT_ACTOR: AtomicU64 = AtomicU64::new(1);

pub fn track_stop(channel: u64, turn: &str, count: StopCount) {
    BOARD.lock().entry(channel).or_default().stop = Some((turn.to_owned(), count));
}

pub(super) fn stop_notice(channel: u64, turn: &str) -> Option<String> {
    let stop = BOARD.lock().get(&channel)?.stop.clone();
    let (_, count) = stop.filter(|(id, _)| id == turn)?;
    let n = *count.lock();
    (n > 0).then(|| crate::services::turn_summary_line::stopped_commands(n as u64))
}

pub struct Publisher {
    channel: u64,
    actor: u64,
}

impl Publisher {
    pub fn new(channel: u64) -> Self {
        let actor = NEXT_ACTOR.fetch_add(1, Ordering::Relaxed);
        Self { channel, actor }
    }

    pub fn publish(&self, progress: ChannelProgress) {
        BOARD.lock().entry(self.channel).or_default().progress = Some((self.actor, progress));
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        let mut board = BOARD.lock();
        if board
            .get(&self.channel)
            .and_then(|entry| entry.progress)
            .is_some_and(|(actor, _)| actor == self.actor)
        {
            board.remove(&self.channel);
        }
    }
}

pub fn read(channel: u64) -> Option<ChannelProgress> {
    Some(BOARD.lock().get(&channel)?.progress?.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ended_actor_leaves_no_position_and_never_removes_its_successor() {
        let first = Publisher::new(7_333_001);
        first.publish(ChannelProgress {
            debt: 1,
            unsealed: false,
            serial: 4,
            ..ChannelProgress::default()
        });
        use crate::test_support::wait::{WAIT_CAP, join_within, recv_within};
        let (query, requests) = std::sync::mpsc::channel();
        let (results, answer) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            for _ in 0..3 {
                recv_within(&requests, WAIT_CAP);
                results.send(read(7_333_001).map(|p| p.serial)).unwrap();
            }
        });
        let observe = || {
            query.send(()).unwrap();
            recv_within(&answer, WAIT_CAP)
        };
        assert_eq!(observe(), Some(4));
        let second = Publisher::new(7_333_001);
        second.publish(ChannelProgress {
            debt: 0,
            unsealed: true,
            serial: 5,
            ..ChannelProgress::default()
        });
        drop(first);
        assert_eq!(observe(), Some(5));
        drop(second);
        assert_eq!(observe(), None);
        join_within(reader, WAIT_CAP);
    }
}
