use std::sync::Arc;
use std::sync::atomic::Ordering;

use poise::serenity_prelude::ChannelId;

use super::FrontierResetState;
use super::lease::DeliveryLeaseCell;

pub struct RelayState {
    pub relay_slot: Arc<std::sync::atomic::AtomicU64>,
    pub confirmed_end_offset: Arc<std::sync::atomic::AtomicU64>,
    pub reset_state: std::sync::Mutex<FrontierResetState>,
    pub last_relay_ts_ms: Arc<std::sync::atomic::AtomicI64>,
    pub reconnect_count: Arc<std::sync::atomic::AtomicU64>,
    pub confirmed_end_generation_mtime_ns: Arc<std::sync::atomic::AtomicI64>,
    pub delivery_lease: Arc<DeliveryLeaseCell>,
}

impl RelayState {
    pub fn new(channel_id: ChannelId, relay_slot: Arc<std::sync::atomic::AtomicU64>) -> Self {
        Self {
            relay_slot,
            confirmed_end_offset: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            reset_state: std::sync::Mutex::new(FrontierResetState::default()),
            last_relay_ts_ms: Arc::new(std::sync::atomic::AtomicI64::new(0)),
            reconnect_count: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            confirmed_end_generation_mtime_ns: Arc::new(std::sync::atomic::AtomicI64::new(0)),
            delivery_lease: Arc::new(DeliveryLeaseCell::new(channel_id)),
        }
    }

    pub fn note_relay_progress_heartbeat(&self, now_ms: i64) {
        self.last_relay_ts_ms.store(now_ms, Ordering::Release);
    }
}
