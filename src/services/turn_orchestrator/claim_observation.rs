use std::collections::VecDeque;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};

use dashmap::DashMap;
use poise::serenity_prelude::{ChannelId, MessageId};

pub const RECENT_CLAIMS_CAP: usize = 64;

static NEXT_INCARNATION: AtomicU64 = AtomicU64::new(1);
static PURGE_EPOCHS: LazyLock<DashMap<ChannelId, u64>> = LazyLock::new(DashMap::new);

fn purge_epoch(channel_id: ChannelId) -> u64 {
    PURGE_EPOCHS.get(&channel_id).map_or(0, |epoch| *epoch)
}

pub(super) fn note_purge(channel_id: ChannelId) {
    *PURGE_EPOCHS.entry(channel_id).or_insert(0) += 1;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaimObservation {
    Actor { incarnation: u64, claim_seq: u64 },
    NoActor { minted: u64, purge_epoch: u64 },
}

impl Default for ClaimObservation {
    fn default() -> Self {
        Self::Actor {
            incarnation: 0,
            claim_seq: 0,
        }
    }
}

impl ClaimObservation {
    pub(super) fn no_actor(channel_id: ChannelId) -> Self {
        let purge_epoch = purge_epoch(channel_id);
        let minted = NEXT_INCARNATION.load(Ordering::SeqCst);
        Self::NoActor {
            minted,
            purge_epoch,
        }
    }
}

pub(super) struct ClaimLog {
    incarnation: u64,
    purge_epoch: u64,
    seq: u64,
    recent: VecDeque<(u64, Vec<MessageId>)>,
}

impl Default for ClaimLog {
    fn default() -> Self {
        Self {
            incarnation: NEXT_INCARNATION.fetch_add(1, Ordering::SeqCst),
            purge_epoch: u64::MAX,
            seq: 0,
            recent: VecDeque::new(),
        }
    }
}

impl ClaimLog {
    pub(super) fn spawned(channel_id: ChannelId) -> Self {
        let purge_epoch = purge_epoch(channel_id);
        Self {
            purge_epoch,
            ..Self::default()
        }
    }

    pub(super) fn observation(&self) -> ClaimObservation {
        ClaimObservation::Actor {
            incarnation: self.incarnation,
            claim_seq: self.seq,
        }
    }

    pub(super) fn record(&mut self, ids: Vec<MessageId>) {
        self.seq += 1;
        self.recent.push_back((self.seq, ids));
        if self.recent.len() > RECENT_CLAIMS_CAP {
            self.recent.pop_front();
        }
    }

    pub(super) fn claimed_since(&self, observed: ClaimObservation, sources: &[MessageId]) -> bool {
        let since = match observed {
            ClaimObservation::Actor {
                incarnation,
                claim_seq,
            } if incarnation == self.incarnation => claim_seq,
            ClaimObservation::NoActor {
                minted,
                purge_epoch,
            } if self.incarnation >= minted && self.purge_epoch == purge_epoch => 0,
            _ => return true,
        };
        if since >= self.seq {
            return since > self.seq;
        }
        let Some(&(oldest, _)) = self.recent.front() else {
            return true;
        };
        oldest > since + 1
            || (self.recent.iter())
                .any(|(seq, ids)| *seq > since && ids.iter().any(|id| sources.contains(id)))
    }
}
