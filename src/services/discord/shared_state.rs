pub mod catch_up_retry;
mod g7_host;
#[path = "gateway_lease_diagnostics.rs"]
pub mod gateway_lease_diagnostics;
pub mod health_ports;
pub mod outbound;
#[path = "router_ports.rs"]
mod router_ports;
pub mod selector_cwd;
pub use router_ports::{ManagedReset, PortFuture, RouterPorts, SeedBlocked};

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::domain::channel::{ChannelInfo, ChannelMessage, MarkedMessage};
use crate::domain::ids::{ChannelId, MessageId, UserId};
use crate::domain::outbound::OutboundDelivery;
use poise::serenity_prelude as serenity;

use crate::domain::provider::ProviderKind;

use super::grant_fence::{GrantFence, GrantGate, ShutdownChange};
use super::turn_finalizer::execution_context::ExecutionContext;
use super::{ModelPickerPendingState, SharedData};
use crate::services::turn_host::TurnHost;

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

#[cfg(windows)]
type IdleResult = Result<
    Vec<Option<crate::services::turn_orchestrator::native_settlement::ClearHostTarget>>,
    bool,
>;

#[cfg(windows)]
pub struct WindowsRelay {
    pub ready: for<'a> fn(&'a str) -> PortFuture<'a, bool>,
    pub idle: for<'a> fn(IdleClear<'a>, &'a [u64], &'a str) -> PortFuture<'a, IdleResult>,
}

#[cfg(windows)]
pub static WINDOWS_RELAY: std::sync::OnceLock<WindowsRelay> = std::sync::OnceLock::new();

#[cfg(windows)]
impl IdleClear<'_> {
    pub async fn run(self, channels: &[u64], actor: &str) -> IdleResult {
        (WINDOWS_RELAY.get().ok_or(false)?.idle)(self, channels, actor).await
    }
}

type BotPort<A, T> = for<'a> fn(&'a RuntimeHttpCache, A) -> PortFuture<'a, T>;
type OutboundPort = fn(&SharedData, Option<&str>) -> Option<Arc<dyn OutboundDelivery>>;

pub struct RuntimePorts {
    pub outbound: OutboundPort,
    pub channel: BotPort<ChannelId, Result<Option<ChannelInfo>, String>>,
    pub message: BotPort<(ChannelId, MessageId), Result<ChannelMessage, String>>,
    pub marked_message: BotPort<MarkedMessage, Result<Option<MessageId>, (String, bool)>>,
    pub thread_starter: BotPort<(ChannelId, ChannelId, MessageId), Option<String>>,
    pub user_name: BotPort<UserId, Option<String>>,
    pub safety_refused: fn(&RuntimeHttpCache, u64, &str),
    pub archive_threads: fn(&RuntimeHttpCache, ChannelId),
    pub safety_reset: fn(u64) -> Option<PortFuture<'static, ()>>,
    pub typing: BotPort<ChannelId, Result<(), String>>,
    pub turn_typing: fn(&Arc<SharedData>, &ProviderKind, &ExecutionContext, &TurnHost),
    pub open_thread: for<'a> fn(
        &'a RuntimeHttpCache,
        ChannelId,
        String,
    ) -> PortFuture<'a, Result<ChannelId, String>>,
    pub close_thread: BotPort<ChannelId, Result<(), String>>,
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
        self.http.bot()
    }
}

impl RuntimeHttpCache {
    pub fn bot(&self) -> Option<Arc<serenity::http::Http>> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(http) = test_rest::current() {
            return Some(http);
        }
        if let Some(ctx) = self.cached_serenity_ctx.get() {
            return Some(ctx.http.clone());
        }
        if let Some(token) = self.cached_bot_token.get() {
            return Some(Arc::new(
                crate::services::discord::outbound::rest::build_serenity_http(token),
            ));
        }
        None
    }

    pub fn owner_bot(&self) -> Result<Arc<serenity::http::Http>, String> {
        self.bot()
            .ok_or_else(|| "channel owner Discord REST credentials unavailable".to_string())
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
    pub model_session_reset_pending: dashmap::DashSet<ChannelId>,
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
