//! Test-only reads of the writer's private state, for tests outside this crate layer.

use super::super::suspension::Suspension;
use super::super::{AlarmSink, DeliveryLease, DiscordPort};
use super::{ChannelWriter, Step};
use crate::services::tui_o::store::ledger::LedgerEntry;

impl<P, L, A> ChannelWriter<P, L, A> {
    pub fn suspension_for_test(&self) -> Suspension {
        self.suspension.clone()
    }
}

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink> ChannelWriter<P, L, A> {
    pub fn record_for_test(&mut self, entry: LedgerEntry) -> Result<(), Step> {
        self.record(entry)
    }
}
