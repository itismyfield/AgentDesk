use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64};

use super::lease::DeliveryLeaseCell;

#[derive(Default)]
pub struct RelayState {
    pub confirmed_end_offset: AtomicU64,
    pub last_relay_ts_ms: AtomicI64,
    pub reconnect_count: AtomicU64,
    pub delivery_lease: Arc<DeliveryLeaseCell>,
}
