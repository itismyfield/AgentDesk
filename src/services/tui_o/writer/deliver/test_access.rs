//! Test-only access used by repost projection tests.

use super::super::suspension::Suspension;
use super::super::{AlarmSink, DeliveryLease, DiscordPort};
use super::{ChannelWriter, Step};
use crate::services::tui_o::store::ledger::{LedgerEntry, PieceRecord};

impl<P, L, A> ChannelWriter<P, L, A> {
    pub fn boot_done_for_test(&self) -> u64 {
        self.boot.done()
    }
}

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink> ChannelWriter<P, L, A> {
    pub fn record_for_test(&mut self, entry: LedgerEntry) -> Result<(), Step> {
        self.record(entry)
    }

    pub fn resume_pieces_for_test(&self) -> Vec<(u64, PieceRecord)> {
        self.resume_pieces()
    }
}

impl<P, L, A> ChannelWriter<P, L, A> {
    pub fn suspension_for_test(&self) -> Suspension {
        self.suspension.clone()
    }
}
