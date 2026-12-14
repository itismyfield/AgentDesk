use super::super::super::{NativeAdmission, NativeCleanup};
use crate::services::discord::{inflight::InflightTurnState, turn_finalizer::TurnKey};
use crate::services::provider::CancelToken;
use crate::services::tui_o::writer::input_facts::native::Evidence;
use std::sync::Arc;

impl NativeCleanup {
    pub fn effect_fixture(
        evidence: Evidence,
        key: TurnKey,
        actor: Arc<CancelToken>,
        row: InflightTurnState,
    ) -> Result<Self, String> {
        Self::capture(
            NativeAdmission {
                evidence,
                registrations_fingerprint: String::new(),
                devices: Vec::new(),
                cleanup: Some((key, actor)),
            },
            Some(row),
            std::time::Instant::now(),
        )
    }
}

tokio::task_local! {
    pub static RECORD_REGISTRY_LOCK:
        (std::path::PathBuf, std::sync::Arc<std::sync::atomic::AtomicBool>);
}

tokio::task_local! {
    pub static HOLD_SETTLEMENT_LOCK: std::fs::File;
}

pub(super) fn lock_registry() -> Option<std::fs::File> {
    RECORD_REGISTRY_LOCK
        .try_with(|(path, entered)| {
            let lock = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path.with_extension("lock"))
                .unwrap();
            lock.try_lock().unwrap();
            entered.store(true, std::sync::atomic::Ordering::SeqCst);
            lock
        })
        .ok()
}
