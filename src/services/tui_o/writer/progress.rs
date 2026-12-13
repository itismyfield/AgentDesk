//! Each running actor's delivery position after each delivered piece and each poll, read by
//! health's stall verdict.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use tokio::time::Instant;

use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::store::ledger::LedgerState;

/// What a channel's actor still had to deliver after its latest delivered piece or poll.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChannelProgress {
    /// Derived pieces not delivered yet, a pending local retry and a `Prepared` without a result.
    pub debt: usize,
    /// A unit was announced whose sealing record is still to come.
    pub unsealed: bool,
    /// The ledger's next serial; it grows with every piece the actor prepares.
    pub serial: u64,
    pub notice_pending: NoticePendingProgress,
}

/// Input notices currently waiting for an ownership decision.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NoticePendingProgress {
    pub count: usize,
    pub oldest_since: Option<Instant>,
}

/// A channel's position: `owed` pieces, a pending local retry and an open `Prepared` are debt.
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

#[derive(Clone)]
pub struct Position {
    pub actor: u64,
    pub progress: ChannelProgress,
    pub source: Option<(SourceId, u64)>,
}

type Board = Mutex<HashMap<u64, Position>>;

static BOARD: std::sync::LazyLock<Board> = std::sync::LazyLock::new(Board::default);

static NEXT_ACTOR: AtomicU64 = AtomicU64::new(1);

fn with_board<R>(use_board: impl FnOnce(&mut HashMap<u64, Position>) -> R) -> R {
    use_board(&mut BOARD.lock().unwrap_or_else(PoisonError::into_inner))
}

/// One actor's entry; dropping it removes the entry unless a later actor already replaced it.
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
        with_board(|board| {
            let source = board
                .get_mut(&self.channel)
                .filter(|entry| entry.actor == self.actor)
                .and_then(|entry| entry.source.take());
            board.insert(
                self.channel,
                Position {
                    actor: self.actor,
                    progress,
                    source,
                },
            );
        });
    }

    pub fn publish_source(&self, progress: ChannelProgress, source: Option<(SourceId, u64)>) {
        with_board(|board| {
            board.insert(
                self.channel,
                Position {
                    actor: self.actor,
                    progress,
                    source,
                },
            )
        });
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        with_board(|board| {
            if board
                .get(&self.channel)
                .is_some_and(|entry| entry.actor == self.actor)
            {
                board.remove(&self.channel);
            }
        });
    }
}

/// The position the running actor of `channel` last published; `None` when no actor runs.
pub fn read(channel: u64) -> Option<ChannelProgress> {
    with_board(|board| board.get(&channel).map(|entry| entry.progress))
}

pub fn read_position(channel: u64) -> Option<Position> {
    with_board(|board| board.get(&channel).cloned())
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
