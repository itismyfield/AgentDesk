use std::sync::Mutex;

use super::super::{AlarmSink, DeliveryLease, DiscordPort};
use super::{ChannelWriter, LAST_POSTED, Step};
use crate::services::tui_o::store::ledger::LedgerEntry;

pub fn last_posted(channel: u64) -> Option<u64> {
    let posted = LAST_POSTED
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    posted.get(&channel).copied()
}

pub fn forget_posted_for_tests(channel: u64) -> std::sync::MutexGuard<'static, ()> {
    static RESTARTS: Mutex<()> = Mutex::new(());
    let restart = RESTARTS.lock().unwrap_or_else(|poison| poison.into_inner());
    LAST_POSTED
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .remove(&channel);
    restart
}

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink> ChannelWriter<P, L, A> {
    pub fn record_for_test(&mut self, entry: LedgerEntry) -> Result<(), Step> {
        self.record(entry)
    }

    pub async fn repost_turn_for_test(&mut self) {
        self.repost_turn().await;
    }
}
