#[cfg(unix)]
use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use tokio::time::Instant;

use crate::domain::ids::ChannelId;

use super::SharedData;
pub use super::shared_state::UtilityBotUserIdResolution;
use crate::domain::bot_role::UtilityBotRole;
use crate::domain::provider::ProviderKind;

async fn read_live(
    shared: &Arc<SharedData>,
    channel: u64,
    after: Option<u64>,
) -> Result<Vec<adk_runtime::services::transcript_view::LiveTranscriptView>, String> {
    use super::finish::terminal_handler::writer_completion::live_agent;
    use adk_runtime::services::transcript_view::LiveTranscriptView;

    let runtime = Arc::clone(shared);
    let recorded = tokio::task::spawn_blocking(move || {
        super::agy_delivery::running_transcript(
            runtime.provider.as_str(),
            &runtime.token_hash,
            &runtime.receiver_gate,
            channel,
            after,
        )
    })
    .await
    .map_err(|err| err.to_string())
    .and_then(|result| result);
    #[cfg(unix)]
    let native = super::finish::live_turn::read(shared, channel, after).await;
    #[cfg(not(unix))]
    let native: Result<Vec<LiveTranscriptView>, String> = Ok(Vec::new());
    match (recorded, native) {
        (Ok(Some((mut live, channel_name))), others) => {
            live.turn.agent_id = live_agent(
                shared.pg_pool.as_ref(),
                channel,
                channel_name.as_deref(),
                live.turn.session_key.as_deref(),
            )
            .await;
            let mut turns: Vec<LiveTranscriptView> = others.unwrap_or_default();
            turns.retain(|v| v.turn.turn_id != live.turn.turn_id);
            turns.push(live);
            Ok(turns)
        }
        (Err(detail), Ok(turns)) if turns.is_empty() => Err(detail),
        (_, native) => native,
    }
}

pub(in crate::services::chat) use adk_engine::services::turn_ports::relay_state;
pub use adk_engine::services::turn_ports::state;

pub mod boot_hold;
mod channel_clear;
mod consumer_ports;
pub mod e2e_cells;
pub use consumer_ports::resume_ports;
mod headless_turn;
pub(in crate::services::chat) mod mailbox;
mod mailbox_execution;
pub use mailbox_execution::{MailboxRepairError, repair_ended_mailbox};
mod provider_probe;
pub mod provider_reasons;
pub use provider_reasons::{PROVIDER_BARE_REASONS, PROVIDER_COUNTED_REASONS};
pub mod recovery;
#[path = "../discord/reply_bots.rs"]
pub mod reply_bots;
pub mod role_expected;
pub mod runtime_registry;
pub use channel_clear::ChannelClearError;
pub mod relay_snapshot;
mod runtime_resolve;
pub mod session_enrichment;
pub mod snapshot;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
mod thread_turn;
pub mod transcript_binding_stall;
pub mod waiting_inputs;
pub use thread_turn::ThreadTurnRuntime;
pub mod turn_deliver;
mod unbound_owners;
pub(in crate::services::chat) use super::shared_state::health_ports::UnboundRuntimeSnapshot;

mod presence_unknown;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use super::watch::supervisor::tests::seed_long_unknown_for_tests;
#[cfg(any(test, feature = "test-support"))]
pub use super::watch::supervisor::tests::seed_presence_for_tests;
pub use super::watch::supervisor::{status as turn_presence_status, turn_busy};
#[cfg(any(test, feature = "test-support"))]
pub use crate::domain::human_input::{HumanInputDelivery, HumanInputError};
pub use headless_turn::start_headless_agent_turn;
pub use headless_turn::{HttpStart, RotationHold};
pub use mailbox::{MailboxExecution, purge_idle_channel_mailbox_registry_entry};
pub use presence_unknown::attach_turn_presence_unknown;
#[cfg(any(test, feature = "test-support"))]
pub use recovery::TOKEN_SUPERSEDED_PATH;
#[allow(unused_imports)]
pub use recovery::self_watchdog;
#[allow(unused_imports)]
pub use recovery::{
    HardStopRuntimeResult, PendingQueueSnapshot, PostCancelDrainOutcome, ProviderMailboxState,
    RuntimeTurnStopResult, finish_cancelled_provider_channel_mailbox,
    provider_channel_mailbox_state, schedule_pending_queue_drain_after_cancel,
    snapshot_pending_queue_state, spawn_watchdog,
    stop_providerless_runtime_turn_preserving_watcher_strict_ownership,
    stop_runtime_turn_preserving_watcher,
};
#[cfg(any(test, feature = "test-support"))]
pub use runtime_resolve::owner_runtime_for_tests;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use transcript_binding_stall::o_verdict_for_tests;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use turn_deliver::inject_tests::{
    BusyChannel, HostedReadyChannel, claim_kinded, end_turn, hold_busy_channel, inject_hook,
    queue_texts, register_inject_runtime, register_inject_runtime_for_provider,
    start_without_gateway,
};
pub use turn_deliver::{HumanInputRequest, deliver_human_input, preflight_human_input};
#[cfg(any(test, feature = "test-support"))]
pub use turn_deliver::{register_bot_auth_for_tests, set_human_input_auth_for_tests};
pub mod routine_ports;
pub use runtime_resolve::resolve_intake_worker_runtime;
use runtime_resolve::{resolve_direct_channel_shared, resolve_existing_channel_shared};
#[allow(unused_imports)]
pub use snapshot::{
    DiscordHealthSnapshot, HealthStatus, WatcherStateSnapshot, build_health_snapshot,
    build_public_health_snapshot,
};

pub(super) mod registry {
    use super::Instant;
    use serde::Serialize;
    use std::sync::{Arc, atomic::AtomicU64};
    #[derive(Clone)]
    pub(in crate::services::chat) struct ProviderEntry<T> {
        pub(in crate::services::chat) name: String,
        pub(in crate::services::chat) shared: T,
        pub(in crate::services::chat) role: ProviderRuntimeRole,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub(in crate::services::chat) enum ProviderRuntimeRole {
        Gateway,
        Standby,
        Worker,
    }

    impl ProviderRuntimeRole {
        pub(in crate::services::chat) fn requires_gateway_connection(self) -> bool {
            matches!(self, Self::Gateway)
        }
    }

    pub struct HealthRegistry<T, B> {
        pub(super) providers: Arc<tokio::sync::Mutex<Vec<ProviderEntry<T>>>>,
        pub(super) registrations: AtomicU64,
        pub(super) started_at: Instant,
        pub bots: B,
        #[cfg(any(test, feature = "test-support"))]
        pub decision_deliveries: std::sync::OnceLock<std::sync::Mutex<Vec<String>>>,
    }
}
pub use super::state::HealthRegistry;
pub(super) use super::state::ProviderEntry;
pub(super) use registry::ProviderRuntimeRole;

pub(in crate::services::chat) use startup::{
    RECONCILE_STALL_AFTER, note_startup_doctor_saw_empty_registry,
    startup_doctor_saw_empty_registry,
};
mod startup {
    use std::sync::atomic::Ordering;
    pub(in crate::services::chat) const RECONCILE_STALL_AFTER: std::time::Duration =
        std::time::Duration::from_secs(180);

    static STARTUP_DOCTOR_SAW_EMPTY_REGISTRY: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    pub(in crate::services::chat) fn note_startup_doctor_saw_empty_registry() {
        STARTUP_DOCTOR_SAW_EMPTY_REGISTRY.store(true, Ordering::Release);
    }

    pub(in crate::services::chat) fn startup_doctor_saw_empty_registry() -> bool {
        STARTUP_DOCTOR_SAW_EMPTY_REGISTRY.load(Ordering::Acquire)
    }
}

fn agy_gateway_restarting(shared: &SharedData) -> bool {
    shared.restart.shutting_down.load(Ordering::Acquire)
        || shared.restart.restart_pending.load(Ordering::Acquire)
}

impl HealthRegistry {
    pub fn with_ports(bots: super::shared_state::RegistryPorts) -> Self {
        super::terminal::install_observer_publication();
        Self {
            providers: Arc::default(),
            registrations: AtomicU64::new(0),
            started_at: Instant::now(),
            bots,
            #[cfg(any(test, feature = "test-support"))]
            decision_deliveries: Default::default(),
        }
    }

    pub async fn restart_in_progress(&self) -> bool {
        self.providers
            .lock()
            .await
            .iter()
            .any(|entry| agy_gateway_restarting(&entry.shared))
    }

    pub async fn register_standby(&self, name: String, shared: Arc<SharedData>) {
        self.register_with_role(name, shared, ProviderRuntimeRole::Standby)
            .await;
    }

    pub async fn register_worker(&self, name: String, shared: Arc<SharedData>) {
        self.register_with_role(name, shared, ProviderRuntimeRole::Worker)
            .await;
    }

    pub async fn all_providers_are_standby(&self) -> bool {
        let providers = self.providers.lock().await;
        !providers.is_empty()
            && providers
                .iter()
                .all(|entry| entry.role == ProviderRuntimeRole::Standby)
    }

    pub async fn provider_runtimes(&self) -> Vec<Arc<SharedData>> {
        self.providers
            .lock()
            .await
            .iter()
            .map(|entry| entry.shared.clone())
            .collect()
    }

    pub async fn register(&self, name: String, shared: Arc<SharedData>) {
        self.register_with_role(name, shared, ProviderRuntimeRole::Gateway)
            .await;
    }

    async fn register_with_role(
        &self,
        name: String,
        shared: Arc<SharedData>,
        role: ProviderRuntimeRole,
    ) {
        let mut providers = self.providers.lock().await;
        if providers
            .iter()
            .any(|entry| std::sync::Arc::ptr_eq(&entry.shared, &shared))
        {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::warn!(
                "  [{ts}] ⚠ duplicate health runtime registration ignored: {}",
                name
            );
            return;
        }
        if providers.iter().any(|entry| entry.name == name) {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] 🩺 registering additional health runtime for provider: {}",
                name
            );
        }
        providers.push(ProviderEntry { name, shared, role });
        self.registrations.fetch_add(1, Ordering::AcqRel);
        super::pg_wakeup::wake_local(super::pg_wakeup::Topic::Handoff);
    }

    pub(super) async fn provider_entries_snapshot(&self) -> Vec<ProviderEntry> {
        self.providers.lock().await.clone()
    }

    pub(super) async fn registered_provider_count(&self) -> usize {
        self.providers.lock().await.len()
    }

    pub(super) fn registration_generation(&self) -> u64 {
        self.registrations.load(Ordering::Acquire)
    }

    pub async fn runtime_for_new_input(
        &self,
        provider: &ProviderKind,
        channel_id: ChannelId,
    ) -> Result<Arc<SharedData>, String> {
        resolve_direct_channel_shared(self, channel_id, provider).await
    }

    pub async fn shared_for_provider_on_channel(
        &self,
        provider: &ProviderKind,
        channel_id: ChannelId,
    ) -> Option<Arc<SharedData>> {
        resolve_existing_channel_shared(self, channel_id, provider)
            .await
            .ok()
    }

    #[cfg(unix)]
    pub async fn agy_recorded_input_readiness_by(
        &self,
        channels: &[u64],
        deadline: tokio::time::Instant,
    ) -> HashMap<u64, Result<(), &'static str>> {
        use tokio::time::{Instant, timeout_at};
        let expired = Err("ACP readiness deadline exceeded");
        let timed_out = || channels.iter().map(|&channel| (channel, expired)).collect();
        if channels.is_empty() || Instant::now() >= deadline {
            return timed_out();
        }
        let Ok(entries) = timeout_at(deadline, self.provider_entries_snapshot()).await else {
            return timed_out();
        };
        let entries = &entries;
        let checks = channels.iter().copied().map(|id| async move {
            let check = async {
                if id == 0 {
                    return Err("ACP channel is invalid");
                }
                let channel = ChannelId::new(id);
                let shared = runtime_resolve::resolve_confirmed_gateway_channel_shared(
                    entries,
                    channel,
                    &ProviderKind::Antigravity,
                )
                .await
                .ok_or("ACP channel owner is unconfirmed")?;
                shared.delivery_io(channel)?;
                super::input::start::agy_recorded_input_readiness(&shared, channel)
            };
            (id, timeout_at(deadline, check).await.unwrap_or(expired))
        });
        futures::future::join_all(checks)
            .await
            .into_iter()
            .collect()
    }

    pub(in crate::services::chat) async fn all_shared_for_provider(
        &self,
        provider: &ProviderKind,
    ) -> Vec<Arc<SharedData>> {
        consumer_ports::provider_runtimes_named(&self.providers, provider).await
    }

    pub async fn live_turns(
        &self,
        provider: &ProviderKind,
        channel: u64,
        after: Option<u64>,
    ) -> (
        Vec<adk_runtime::services::transcript_view::LiveTranscriptView>,
        Option<String>,
    ) {
        let (mut turns, mut unreadable) = (Vec::new(), None);
        let mut seen = std::collections::HashSet::new();
        for shared in self.all_shared_for_provider(provider).await {
            match read_live(&shared, channel, after).await {
                Ok(live) => turns.extend(
                    live.into_iter()
                        .filter(|v| seen.insert(v.turn.turn_id.clone())),
                ),
                Err(detail) => unreadable = Some(detail),
            }
        }
        (turns, unreadable)
    }

    pub async fn registered_token_hashes(&self, provider: &ProviderKind) -> Vec<String> {
        let mut hashes: Vec<String> = self
            .providers
            .lock()
            .await
            .iter()
            .filter(|entry| entry.name.eq_ignore_ascii_case(provider.as_str()))
            .map(|entry| entry.shared.token_hash.clone())
            .collect();
        hashes.sort();
        hashes.dedup();
        hashes
    }

    pub async fn init_bot_tokens(&self) {
        (self.bots.init)(self);
    }

    pub async fn utility_bot_user_id(&self, role: UtilityBotRole) -> Option<u64> {
        (self.bots.identity)(self, role).await.user_id()
    }
}

#[cfg(test)]
#[path = "status/registry_tests.rs"]
mod tests;
