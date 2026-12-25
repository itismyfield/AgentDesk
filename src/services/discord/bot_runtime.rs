#[cfg(any(test, feature = "test-support"))]
use super::fs;
use super::{
    Arc, AtomicUsize, ChannelId, Duration, MessageId, Ordering, ProviderKind, SharedData,
    runtime_store,
};

pub const UPLOAD_CLEANUP_INTERVAL: Duration = Duration::from_secs(60 * 60);

pub const UPLOAD_MAX_AGE: Duration = Duration::from_secs(3 * 24 * 60 * 60);

pub const RESTART_REPORT_FLUSH_INTERVAL: Duration = Duration::from_secs(1);

pub const DEFERRED_RESTART_POLL_INTERVAL: Duration = Duration::from_secs(10);

pub fn advance_last_message_checkpoint(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    message_id: MessageId,
) -> u64 {
    let message_id = message_id.get();
    let checkpoint = *shared
        .last_message_ids
        .entry(channel_id)
        .and_modify(|current| *current = (*current).max(message_id))
        .or_insert(message_id);
    runtime_store::save_last_message_id(provider.as_str(), channel_id.get(), checkpoint);
    checkpoint
}

pub fn persist_last_message_checkpoints(shared: &SharedData, provider: &ProviderKind) {
    let ids = shared
        .last_message_ids
        .iter()
        .map(|entry| (entry.key().get(), *entry.value()))
        .collect();
    runtime_store::save_all_last_message_ids(provider.as_str(), &ids);
}

#[cfg(any(test, feature = "test-support"))]
pub fn check_deferred_restart(shared: &SharedData) {
    if !shared
        .restart
        .restart_pending
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        return;
    }
    if shared
        .restart
        .shutdown_counted
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Relaxed,
        )
        .is_err()
    {
        return;
    }
    if shared
        .restart
        .shutdown_remaining
        .fetch_sub(1, std::sync::atomic::Ordering::AcqRel)
        != 1
    {
        return;
    }
    let version = crate::config::runtime_root()
        .map(|root| root.join("restart_pending"))
        .and_then(|marker| {
            let version = fs::read_to_string(&marker).unwrap_or_default();
            let _ = fs::remove_file(&marker);
            Some(version)
        })
        .unwrap_or_default();
    let version = version.trim();
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::info!(target: "agentdesk::services::discord", "  [{ts}] 🔄 Deferred restart quick-exit requested for v{version}");
    std::process::exit(0);
}

pub fn saturating_decrement_counter(counter: &AtomicUsize) -> bool {
    counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            current.checked_sub(1)
        })
        .is_ok()
}

pub fn saturating_decrement_global_active(shared: &SharedData) -> bool {
    super::saturating_decrement_counter(shared.restart.global_active.as_ref())
}

pub fn increment_global_active(shared: &SharedData, reason: &str) -> usize {
    increment_counter(shared.restart.global_active.as_ref(), reason)
}

pub fn increment_counter(counter: &AtomicUsize, reason: &str) -> usize {
    let next = counter.fetch_add(1, Ordering::Relaxed) + 1;
    tracing::debug!(
        target: "agentdesk::global_active",
        reason,
        global_active = next,
        "global_active increment"
    );
    next
}

pub struct Data {
    pub shared: Arc<SharedData>,
    pub token: String,
    pub provider: ProviderKind,
}

pub fn mark_reconcile_complete(shared: &SharedData) {
    let duration_ms = shared.restart.recovery_started_at.elapsed().as_millis();
    let duration_ms = duration_ms.min(u64::MAX as u128) as u64;
    let _ = shared.restart.recovery_duration_ms.compare_exchange(
        0,
        duration_ms,
        std::sync::atomic::Ordering::AcqRel,
        std::sync::atomic::Ordering::Relaxed,
    );
    shared
        .restart
        .reconcile_done
        .store(true, std::sync::atomic::Ordering::Release);
}

#[cfg(all(target_os = "linux", any(test, feature = "test-support")))]
pub fn mark_reconcile_complete_for_test(shared: &SharedData) {
    mark_reconcile_complete(shared);
}

pub type Error = Box<dyn std::error::Error + Send + Sync>;

pub type Context<'a> = poise::Context<'a, Data, Error>;

#[derive(Clone, Copy, Debug, Default)]
pub struct IdleQueueKickoffChannelOutcome {
    pub started: bool,
}
