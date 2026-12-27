pub mod catch_up_retry;
mod g7_host;
#[path = "gateway_lease_diagnostics.rs"]
pub mod gateway_lease_diagnostics;
pub mod health_ports;
#[path = "router_ports.rs"]
mod router_ports;
pub mod selector_cwd;
pub use router_ports::{PortFuture, PromoteBlockedFuture, RouterPorts};

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};

use poise::serenity_prelude as serenity;
use poise::serenity_prelude::{ChannelId, MessageId};

use crate::domain::provider::ProviderKind;

use super::grant_fence::{GrantFence, GrantGate, ShutdownChange};
use super::{ModelPickerPendingState, SharedData};

type CatchUpRetrySweep = for<'a> fn(
    &'a Arc<serenity::Http>,
    &'a Arc<SharedData>,
    &'a ProviderKind,
    &'a std::collections::HashMap<ChannelId, catch_up_retry::CatchUpRetryState>,
) -> PortFuture<'a, ()>;

#[cfg(unix)]
pub type ChannelOwners = super::native_owners::ChannelOwners<SharedData>;
#[cfg(unix)]
pub type NativeClearPorts = super::native_owners::NativeClearPorts<SharedData>;

#[cfg(unix)]
#[derive(Clone, Copy)]
pub struct IdleClear<'a>(
    pub &'a Arc<poise::serenity_prelude::Http>,
    pub &'a Arc<SharedData>,
);

#[cfg(unix)]
impl IdleClear<'_> {
    pub async fn run(self, channels: &[u64], actor: &str) -> super::native_owners::IdleResult {
        let owners = self.1.restart.native_channel_owners.get().ok_or(false)?;
        (owners.clear_ports().ok_or(false)?.idle)(self.0, self.1, channels, actor).await
    }
}

pub struct RuntimePorts {
    pub catch_up_retry_sweep: CatchUpRetrySweep,
    #[cfg(unix)]
    pub consent_endpoint: fn(u64) -> Option<crate::services::hosted_launch::HostedLaunchEndpoint>,
}

pub struct RuntimeHttpCache {
    pub cached_serenity_ctx: tokio::sync::OnceCell<serenity::Context>,
    pub cached_bot_token: tokio::sync::OnceCell<String>,
}

impl SharedData {
    pub fn provider_http(&self, ctx: &serenity::Context) -> Arc<serenity::Http> {
        self.serenity_http_or_token_fallback()
            .unwrap_or_else(|| ctx.http.clone())
    }

    pub fn serenity_http_or_token_fallback(&self) -> Option<Arc<serenity::http::Http>> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(http) = test_rest::current() {
            return Some(http);
        }
        if let Some(ctx) = self.http.cached_serenity_ctx.get() {
            return Some(ctx.http.clone());
        }
        if let Some(token) = self.http.cached_bot_token.get() {
            return Some(Arc::new(
                adk_runtime::services::discord_http::build_serenity_http(token),
            ));
        }
        None
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "shared_state_rest_hook_test_support.rs"]
mod shared_state_rest_hook_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod test_rest {
    pub(super) use super::shared_state_rest_hook_tests::current;
    pub use super::shared_state_rest_hook_tests::{Guard, install, recording_mock};
}

pub struct SessionOverrideState {
    pub model_overrides: dashmap::DashMap<ChannelId, String>,
    pub fast_mode_channels: dashmap::DashSet<ChannelId>,
    pub fast_mode_session_reset_pending: dashmap::DashSet<String>,
    pub model_session_reset_pending: dashmap::DashSet<ChannelId>,
    pub session_reset_pending: dashmap::DashSet<ChannelId>,
    pub model_picker_pending: dashmap::DashMap<MessageId, ModelPickerPendingState>,
}

pub type IntakeStamp = (std::time::Instant, bool, Option<tokio::time::Instant>);

#[derive(Default)]
pub struct DispatchRoutingState {
    admissions: dashmap::DashMap<u64, Arc<tokio::sync::RwLock<()>>>,
    pub intake_dedup: dashmap::DashMap<String, IntakeStamp>,
    pub cold_intake: super::session_transition::SessionTransitionLocks,
}

impl DispatchRoutingState {
    pub fn admission_gate(&self, channel: u64) -> Arc<tokio::sync::RwLock<()>> {
        let parent = crate::services::tui_o::cutover::writer_policy_channel(channel);
        self.admissions.entry(parent).or_default().clone()
    }
}

pub fn fast_mode_reset_pending_key(
    channel_id: serenity::ChannelId,
    provider: &ProviderKind,
) -> String {
    format!("{}:{}", provider.as_str(), channel_id.get())
}

pub(in crate::services::discord) fn parse_fast_mode_reset_pending_entry(
    entry: &str,
) -> Option<(Option<&str>, serenity::ChannelId)> {
    if let Some((provider_id, raw_channel_id)) = entry.split_once(':') {
        let channel_id = raw_channel_id
            .parse::<u64>()
            .ok()
            .map(serenity::ChannelId::new)?;
        return Some((Some(provider_id), channel_id));
    }

    entry
        .parse::<u64>()
        .ok()
        .map(serenity::ChannelId::new)
        .map(|channel_id| (None, channel_id))
}

fn fast_mode_reset_entry_matches_channel(entry: &str, channel_id: serenity::ChannelId) -> bool {
    parse_fast_mode_reset_pending_entry(entry)
        .map(|(_, entry_channel_id)| entry_channel_id == channel_id)
        .unwrap_or(false)
}

pub fn fast_mode_reset_entry_matches_provider(
    entry: &str,
    channel_id: serenity::ChannelId,
    provider: &ProviderKind,
) -> bool {
    parse_fast_mode_reset_pending_entry(entry)
        .map(|(provider_id, entry_channel_id)| {
            entry_channel_id == channel_id
                && provider_id
                    .map(|entry_provider| entry_provider.eq_ignore_ascii_case(provider.as_str()))
                    .unwrap_or(true)
        })
        .unwrap_or(false)
}

pub fn fast_mode_reset_pending_for_provider(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
    provider: &ProviderKind,
) -> bool {
    shared
        .overrides
        .fast_mode_session_reset_pending
        .iter()
        .any(|entry| fast_mode_reset_entry_matches_provider(entry.key(), channel_id, provider))
}

pub fn any_fast_mode_reset_pending(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
) -> bool {
    shared
        .overrides
        .fast_mode_session_reset_pending
        .iter()
        .any(|entry| fast_mode_reset_entry_matches_channel(entry.key(), channel_id))
}

pub fn clear_fast_mode_reset_pending_for_provider(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
    provider: &ProviderKind,
) -> bool {
    let provider_key = fast_mode_reset_pending_key(channel_id, provider);
    shared
        .overrides
        .fast_mode_session_reset_pending
        .remove(&provider_key)
        .is_some()
}

pub fn clear_fast_mode_reset_pending_for_channel(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
) -> bool {
    let keys: Vec<String> = shared
        .overrides
        .fast_mode_session_reset_pending
        .iter()
        .filter_map(|entry| {
            fast_mode_reset_entry_matches_channel(entry.key(), channel_id)
                .then(|| entry.key().clone())
        })
        .collect();

    let had_entries = !keys.is_empty();
    for key in keys {
        shared
            .overrides
            .fast_mode_session_reset_pending
            .remove(&key);
    }
    had_entries
}

pub fn sync_session_reset_pending(shared: &Arc<SharedData>, channel_id: serenity::ChannelId) {
    if any_fast_mode_reset_pending(shared, channel_id)
        || shared
            .overrides
            .model_session_reset_pending
            .contains(&channel_id)
    {
        shared.overrides.session_reset_pending.insert(channel_id);
    } else {
        shared.overrides.session_reset_pending.remove(&channel_id);
    }
}

pub fn channel_fast_mode_enabled(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
) -> bool {
    shared.overrides.fast_mode_channels.contains(&channel_id)
}

pub struct RestartLifecycle {
    pub timer_woken: dashmap::DashMap<u64, bool>,
    pub restoring_inputs: std::sync::atomic::AtomicBool,
    pub boot_live_history: Mutex<VecDeque<ChannelId>>,
    pub channel_recovery: std::sync::OnceLock<dashmap::DashMap<ChannelId, Vec<RestartWork>>>,
    pub replay_restart:
        std::sync::OnceLock<crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot>,
    #[cfg(unix)]
    pub native_channel_owners: std::sync::OnceLock<ChannelOwners>,
    pub recovering_channels: dashmap::DashMap<ChannelId, std::time::Instant>,
    pub shutting_down: Arc<std::sync::atomic::AtomicBool>,
    pub input_grants: Arc<GrantGate>,
    pub intake_worker_lifecycle: crate::services::cluster::intake_worker::IntakeWorkerLifecycle,
    pub current_generation: u64,
    pub restart_pending: Arc<std::sync::atomic::AtomicBool>,
    pub reconcile_done: Arc<std::sync::atomic::AtomicBool>,
    pub deferred_hook_backlog: std::sync::atomic::AtomicUsize,
    pub deferred_hook_channels: dashmap::DashMap<ChannelId, Arc<super::queue_io::BackstopSlot>>,
    pub queue_transition_waiters: dashmap::DashSet<(ChannelId, ChannelId)>,
    pub setting_commands: super::session_transition::SessionTransitionLocks,
    pub queue_release_waits: dashmap::DashMap<ChannelId, tokio::task::AbortHandle>,
    pub recovery_started_at: std::time::Instant,
    pub recovery_duration_ms: std::sync::atomic::AtomicU64,
    pub global_active: Arc<std::sync::atomic::AtomicUsize>,
    pub global_finalizing: Arc<std::sync::atomic::AtomicUsize>,
    pub shutdown_remaining: Arc<std::sync::atomic::AtomicUsize>,
    pub shutdown_counted: std::sync::atomic::AtomicBool,
    pub shutdown_slot_consumed: std::sync::atomic::AtomicBool,
    pub gateway_waiter_cancellation: std::sync::Mutex<
        Option<crate::services::cluster::intake_worker_capabilities::GatewayWaiterCancellation>,
    >,
    pub gateway_lease_diagnostics: gateway_lease_diagnostics::Diagnostics,
    pub gateway_handback_health: GatewayHandbackHealth,
}

pub const GATEWAY_HANDBACK_REASON_FRESH: std::time::Duration = std::time::Duration::from_secs(120);
pub type GatewayHandbackHealth = Arc<std::sync::RwLock<Option<(std::time::Instant, String)>>>;

#[derive(Clone)]
pub(in crate::services) struct ShutdownReader(Arc<std::sync::atomic::AtomicBool>);

impl ShutdownReader {
    pub(in crate::services) fn load(&self, order: Ordering) -> bool {
        self.0.load(order)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RestartWork {
    History,
    Queue,
    Owner,
}

impl SharedData {
    pub fn channel_restart_recovery_pending(&self, channel: ChannelId) -> bool {
        self.restart.channel_recovery.get().map_or_else(
            || !self.restart.reconcile_done.load(Ordering::Acquire),
            |pending| pending.contains_key(&channel),
        )
    }

    pub fn note_live_history(&self, channel: ChannelId) {
        if let Some(pending) = self.restart.channel_recovery.get()
            && let Some(parts) = pending.get(&channel)
            && parts.contains(&RestartWork::History)
        {
            let mut live = self.restart.live_history_waiters();
            if !live.contains(&channel) {
                live.push_back(channel);
            }
        }
    }

    pub fn restart_work_in_scope(&self, channel: ChannelId, work: RestartWork) -> bool {
        self.restart.channel_recovery.get().is_none_or(|pending| {
            pending
                .get(&channel)
                .is_some_and(|parts| parts.contains(&work))
        })
    }

    pub fn register_restart_recovery(
        &self,
        candidates: impl IntoIterator<Item = (ChannelId, RestartWork)>,
    ) {
        self.restart.channel_recovery.get_or_init(|| {
            let pending = dashmap::DashMap::<ChannelId, Vec<RestartWork>>::new();
            for (channel, work) in candidates {
                pending.entry(channel).or_default().push(work);
            }
            pending
        });
    }

    pub fn finish_restart_work(self: &Arc<Self>, channel: ChannelId, work: RestartWork) {
        let Some(pending) = self.restart.channel_recovery.get() else {
            return;
        };
        if pending
            .remove_if_mut(&channel, |_, parts| {
                if work == RestartWork::History {
                    self.restart
                        .live_history_waiters()
                        .retain(|id| *id != channel);
                }
                parts.retain(|part| *part != work);
                parts.is_empty()
            })
            .is_some()
            && self.mailbox_peek(channel).is_some()
        {
            super::queue_io::backstop::schedule_recovered_queue_kick(
                self.clone(),
                self.provider.clone(),
                channel,
            );
        }
    }

    pub fn finishing_restart(
        self: &Arc<Self>,
        channel: ChannelId,
        work: RestartWork,
    ) -> impl Drop + '_ {
        FinishingRestart(self, channel, work)
    }

    pub fn remaining_restart_work(&self, work: RestartWork) -> Vec<ChannelId> {
        self.restart
            .channel_recovery
            .get()
            .into_iter()
            .flat_map(|pending| pending.iter())
            .filter_map(|entry| entry.contains(&work).then_some(*entry.key()))
            .collect()
    }
}

struct FinishingRestart<'a>(&'a Arc<SharedData>, ChannelId, RestartWork);

impl Drop for FinishingRestart<'_> {
    fn drop(&mut self) {
        self.0.finish_restart_work(self.1, self.2);
    }
}

impl RestartLifecycle {
    pub fn live_history_waiters(&self) -> MutexGuard<'_, VecDeque<ChannelId>> {
        self.boot_live_history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub fn gateway_handback_reason(&self) -> Option<String> {
        self.gateway_handback_health
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|(hidden_at, _)| std::time::Instant::now() < *hidden_at)
            .map(|(_, reason)| reason.clone())
    }

    pub(in crate::services) fn shutdown_reader(&self) -> ShutdownReader {
        ShutdownReader(self.shutting_down.clone())
    }

    pub fn grant_fence(&self) -> GrantFence {
        GrantFence::new(self.shutting_down.clone(), self.input_grants.clone())
    }

    pub fn legacy_deferred_begin(&self) {
        self.input_grants.publish(ShutdownChange::Begin, || {
            self.shutting_down.store(true, Ordering::SeqCst);
        });
    }

    pub fn legacy_deferred_ack(&self) {
        self.restart_pending.store(true, Ordering::SeqCst);
    }

    pub fn legacy_deferred_rollback(&self) {
        if let Some(waiter) = self
            .gateway_waiter_cancellation
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            waiter.withdraw();
        }
        self.input_grants.publish(ShutdownChange::Rollback, || {
            self.shutting_down.store(false, Ordering::SeqCst);
            self.restart_pending.store(false, Ordering::SeqCst);
        });
    }

    pub fn legacy_promotion_fence(&self) {
        self.restart_pending.store(true, Ordering::SeqCst);
    }

    pub fn legacy_promotion_unfence(&self) {
        self.restart_pending.store(false, Ordering::SeqCst);
    }

    pub fn legacy_lease_lost(&self) {
        self.input_grants.publish(ShutdownChange::Terminal, || {
            self.shutting_down.store(true, Ordering::SeqCst);
            self.restart_pending.store(true, Ordering::SeqCst);
        });
    }

    pub fn legacy_sigterm(&self) {
        self.input_grants.publish(ShutdownChange::Terminal, || {
            self.shutting_down.store(true, Ordering::SeqCst);
            self.restart_pending.store(true, Ordering::SeqCst);
        });
    }
}

#[cfg(test)]
pub(in crate::services::discord) mod restart_lifecycle_tests {

    use std::sync::atomic::Ordering;

    const AGENTDESK_ROOT_DIR_ENV: &str = "AGENTDESK_ROOT_DIR";

    #[tokio::test]
    async fn shutdown_reader_observes_live_writer_and_clone() {
        let shared = super::super::make_shared_data_for_tests();
        let reader = shared.restart.shutdown_reader();
        let handles = [reader.clone(), reader, shared.restart.shutdown_reader()];
        let flag = &shared.restart.shutting_down;
        for expected in [false, true, false, true, false] {
            flag.store(expected, Ordering::SeqCst);
            for (index, handle) in handles.iter().enumerate() {
                let seen = handle.load(Ordering::Acquire);
                assert_eq!(seen, expected, "handle {index} must observe {expected}");
            }
        }
    }

    #[tokio::test]
    async fn legacy_actor_store_matrix_preserves_unwritten_flags() {
        type Row = (&'static str, fn(&super::RestartLifecycle), &'static str);
        let rows: [Row; 7] = [
            ("begin", |r| r.legacy_deferred_begin(), "1-"),
            ("ack", |r| r.legacy_deferred_ack(), "-1"),
            ("rollback", |r| r.legacy_deferred_rollback(), "00"),
            ("fence", |r| r.legacy_promotion_fence(), "-1"),
            ("unfence", |r| r.legacy_promotion_unfence(), "-0"),
            ("lease_lost", |r| r.legacy_lease_lost(), "11"),
            ("sigterm", |r| r.legacy_sigterm(), "11"),
        ];
        let want = |spec: &str, index: usize, seed: bool| match spec.as_bytes()[index] {
            b'1' => true,
            b'0' => false,
            _ => seed,
        };

        let shared = super::super::make_shared_data_for_tests();
        for (name, apply, stores) in rows {
            for seed in [false, true] {
                shared.restart.shutting_down.store(seed, Ordering::SeqCst);
                shared.restart.restart_pending.store(seed, Ordering::SeqCst);
                let expected = (want(stores, 0, seed), want(stores, 1, seed));
                for repeat in 0..2 {
                    apply(&shared.restart);
                    let shutdown = shared.restart.shutting_down.load(Ordering::SeqCst);
                    let pending = shared.restart.restart_pending.load(Ordering::SeqCst);
                    let label = format!("{name} seed={seed} repeat={repeat}");
                    assert_eq!((shutdown, pending), expected, "{label}");
                }
            }
        }
    }

    struct EnvGuard;

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            unsafe {
                std::env::remove_var(AGENTDESK_ROOT_DIR_ENV);
            }
        }
    }

    #[test]
    fn check_deferred_restart_fresh_token_decrements_once_without_exit() {
        let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap());
        }
        let _env_guard = EnvGuard;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let shared = super::super::make_shared_data_for_tests();
            shared.restart.shutdown_remaining.store(2, Ordering::SeqCst);
            shared.restart.restart_pending.store(true, Ordering::SeqCst);

            super::super::check_deferred_restart(&shared);
            assert!(
                shared.restart.shutdown_counted.load(Ordering::Acquire),
                "fresh token must be consumed by the CAS guard"
            );
            assert_eq!(
                shared.restart.shutdown_remaining.load(Ordering::Acquire),
                1,
                "fresh-token branch must decrement shutdown_remaining exactly once"
            );

            super::super::check_deferred_restart(&shared);
            assert_eq!(
                shared.restart.shutdown_remaining.load(Ordering::Acquire),
                1,
                "consumed token must block any further decrement"
            );
        });
    }
}
