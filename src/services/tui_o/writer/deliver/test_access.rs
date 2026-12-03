//! Test-only reads of the writer's private state, for tests outside this crate layer.

use std::collections::HashMap;
use std::sync::Mutex;

use super::super::suspension::Suspension;
use super::super::{AlarmSink, DeliveryLease, DiscordPort};
use super::{ChannelWriter, LAST_POSTED, Step, note_posted};
use crate::services::tui_input::human_frame::history::notice_owner::Batch;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::store::ledger::{LedgerEntry, PieceRecord};

// Tests read the position they set as a late-O-post stimulus; no production path reads it.
pub fn last_posted(channel: u64) -> Option<u64> {
    let posted = LAST_POSTED
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    posted.get(&channel).copied()
}

pub fn note_posted_for_tests(channel: u64, msg_id: u64) {
    note_posted(channel, msg_id);
}

/// What a process restart does to the in-memory position; the guard keeps other restarts out.
pub fn forget_posted_for_tests(channel: u64) -> std::sync::MutexGuard<'static, ()> {
    static RESTARTS: Mutex<()> = Mutex::new(());
    let restart = RESTARTS.lock().unwrap_or_else(|poison| poison.into_inner());
    LAST_POSTED
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .remove(&channel);
    restart
}

impl<P, L, A> ChannelWriter<P, L, A> {
    pub fn notice_owners_for_test(&self) -> &Batch {
        &self.notice_owners
    }

    pub fn notice_pending_for_test(&self) -> &HashMap<(SourceId, u64, u64), String> {
        &self.notice_pending
    }

    pub fn boot_done_for_test(&self) -> u64 {
        self.boot.done()
    }

    pub fn suspension_for_test(&self) -> Suspension {
        self.suspension.clone()
    }
}

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink> ChannelWriter<P, L, A> {
    pub fn resume_pieces_for_test(&self) -> Vec<(u64, PieceRecord)> {
        self.resume_pieces()
    }

    pub fn record_for_test(&mut self, entry: LedgerEntry) -> Result<(), Step> {
        self.record(entry)
    }

    /// One re-post turn, as the actor runs it after a poll.
    pub async fn repost_turn_for_test(&mut self) {
        self.repost_turn().await;
    }
}
