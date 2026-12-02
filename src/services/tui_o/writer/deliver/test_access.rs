//! Test-only access used by repost projection tests.

use super::ChannelWriter;
use super::super::{AlarmSink, DeliveryLease, DiscordPort};
use crate::services::tui_o::store::ledger::PieceRecord;

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink> ChannelWriter<P, L, A> {
    pub fn resume_pieces_for_test(&self) -> Vec<(u64, PieceRecord)> {
        self.resume_pieces()
    }
}
