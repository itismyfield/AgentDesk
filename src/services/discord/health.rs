#[cfg(unix)]
use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use tokio::time::Instant;

use crate::domain::ids::ChannelId;
#[cfg(any(test, feature = "test-support"))]
use poise::serenity_prelude as serenity;

use super::SharedData;
#[cfg(any(test, feature = "test-support"))]
use super::outbound::bot_http::UtilityBotClient;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UtilityBotUserIdResolution {
    Resolved(u64),
    Unconfigured,
    Unavailable,
}

impl UtilityBotUserIdResolution {
    pub fn user_id(self) -> Option<u64> {
        match self {
            Self::Resolved(user_id) => Some(user_id),
            Self::Unconfigured | Self::Unavailable => None,
        }
    }
}

use crate::domain::bot_role::UtilityBotRole;
use crate::domain::provider::ProviderKind;

pub(in crate::services::discord) use adk_engine::services::discord::health::relay_state;
pub use adk_engine::services::discord::health::state;

pub mod boot_hold;
mod channel_clear;
mod consumer_ports;
pub mod e2e_cells;
pub use consumer_ports::resume_ports;
mod headless_turn;
pub(in crate::services::discord) mod mailbox;
mod provider_probe;
pub mod provider_reasons;
pub use provider_reasons::{PROVIDER_BARE_REASONS, PROVIDER_COUNTED_REASONS};
pub mod recovery;
pub mod redaction;
pub(super) mod reply_bots;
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
pub(in crate::services::discord) use super::shared_state::health_ports::UnboundRuntimeSnapshot;

mod presence_unknown;
#[cfg(any(test, feature = "test-support"))]
pub use super::routine_delivery;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use super::turn_presence::supervisor::tests::seed_long_unknown_for_tests;
#[cfg(any(test, feature = "test-support"))]
pub use super::turn_presence::supervisor::tests::seed_presence_for_tests;
pub use super::turn_presence::supervisor::{status as turn_presence_status, turn_busy};
#[cfg(any(test, feature = "test-support"))]
pub use crate::domain::human_input::{HumanInputDelivery, HumanInputError};
#[derive(Clone, Debug, Default)]
pub struct ManualOutboundOptions {
    pub command_audit_actor: Option<crate::services::discord::command_audit::CommandActor>,
    pub output_origin:
        Option<crate::services::cluster::intake_router_hook::owner_record::output::Artifact>,
    pub allow_unbound_internal_channel: bool,
    pub trusted_internal_outbox: bool,
    pub channel_owner_provider: Option<ProviderKind>,
    pub record_transcript: bool,
    pub transcript_source_label: Option<String>,
}

pub use headless_turn::HttpStart;
pub use headless_turn::start_headless_agent_turn;
pub use mailbox::purge_idle_channel_mailbox_registry_entry;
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
pub use turn_deliver::{HumanInputRequest, deliver_human_input};
pub use turn_deliver::{deliver_with_reply, preflight_human_input};
#[cfg(any(test, feature = "test-support"))]
pub use turn_deliver::{register_bot_auth_for_tests, set_human_input_auth_for_tests};
pub mod routine_ports;
use runtime_resolve::resolve_direct_channel_shared;
pub use runtime_resolve::resolve_intake_worker_runtime;
#[allow(unused_imports)]
pub use snapshot::{
    DiscordHealthSnapshot, HealthStatus, WatcherStateSnapshot, build_health_snapshot,
    build_public_health_snapshot,
};

pub(super) mod registry {
    use super::Instant;
    use crate::services::discord::shared_state::health_ports::RegistryPorts;
    use serde::Serialize;
    use std::sync::{Arc, atomic::AtomicU64};
    #[derive(Clone)]
    pub(in crate::services::discord) struct ProviderEntry<T> {
        pub(in crate::services::discord) name: String,
        pub(in crate::services::discord) shared: T,
        pub(in crate::services::discord) role: ProviderRuntimeRole,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub(in crate::services::discord) enum ProviderRuntimeRole {
        Gateway,
        Standby,
        Worker,
    }

    impl ProviderRuntimeRole {
        pub(in crate::services::discord) fn requires_gateway_connection(self) -> bool {
            matches!(self, Self::Gateway)
        }
    }

    pub struct HealthRegistry<T> {
        pub(super) providers: Arc<tokio::sync::Mutex<Vec<ProviderEntry<T>>>>,
        pub(super) registrations: AtomicU64,
        pub(super) started_at: Instant,
        pub(in crate::services::discord) bots: RegistryPorts,
        #[cfg(any(test, feature = "test-support"))]
        pub decision_deliveries: std::sync::OnceLock<std::sync::Mutex<Vec<String>>>,
    }
}
pub use super::shared_data::HealthRegistry;
pub(super) use super::shared_data::ProviderEntry;
pub(super) use registry::ProviderRuntimeRole;

pub(in crate::services::discord) use startup::{
    RECONCILE_STALL_AFTER, note_startup_doctor_saw_empty_registry,
    startup_doctor_saw_empty_registry,
};
mod startup {
    use std::sync::atomic::Ordering;
    pub(in crate::services::discord) const RECONCILE_STALL_AFTER: std::time::Duration =
        std::time::Duration::from_secs(180);

    static STARTUP_DOCTOR_SAW_EMPTY_REGISTRY: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    pub(in crate::services::discord) fn note_startup_doctor_saw_empty_registry() {
        STARTUP_DOCTOR_SAW_EMPTY_REGISTRY.store(true, Ordering::Release);
    }

    pub(in crate::services::discord) fn startup_doctor_saw_empty_registry() -> bool {
        STARTUP_DOCTOR_SAW_EMPTY_REGISTRY.load(Ordering::Acquire)
    }
}

fn agy_gateway_restarting(shared: &SharedData) -> bool {
    shared.restart.shutting_down.load(Ordering::Acquire)
        || shared.restart.restart_pending.load(Ordering::Acquire)
}

impl HealthRegistry {
    #[cfg(any(test, feature = "test-support"))]
    pub fn new() -> Self {
        super::outbound::bot_http::new_registry()
    }

    pub(super) fn with_ports(bots: super::shared_state::health_ports::RegistryPorts) -> Self {
        super::tui_prompt_relay::install_observer_publication();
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

    #[cfg(any(test, feature = "test-support"))]
    pub async fn set_utility_bot_http_for_tests(
        &self,
        role: UtilityBotRole,
        http: Arc<serenity::Http>,
    ) {
        *super::outbound::bot_http::clients(self)
            .utility_bot(role)
            .client() = UtilityBotClient::with_http(http);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn set_utility_bot_user_id_for_tests(&self, role: UtilityBotRole, id: u64) {
        let client = super::outbound::bot_http::clients(self)
            .utility_bot(role)
            .client()
            .clone();
        client.user_id.set(id).unwrap();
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

    pub(in crate::services::discord) async fn provider_runtimes(&self) -> Vec<Arc<SharedData>> {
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

    pub async fn shared_for_provider_on_channel(
        &self,
        provider: &ProviderKind,
        channel_id: ChannelId,
    ) -> Option<Arc<SharedData>> {
        resolve_direct_channel_shared(self, channel_id, provider)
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
                Self::live_delivery_runtime(&shared)?;
                if agy_gateway_restarting(&shared) {
                    return Err("ACP gateway is restarting");
                }
                super::router::message_handler::agy_recorded_input_readiness(&shared, channel)
            };
            (id, timeout_at(deadline, check).await.unwrap_or(expired))
        });
        futures::future::join_all(checks)
            .await
            .into_iter()
            .collect()
    }

    pub(in crate::services::discord) async fn all_shared_for_provider(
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
        #[cfg(unix)]
        {
            use crate::services::discord::turn_finalizer::live_turn;
            let (mut turns, mut unreadable) = (Vec::new(), None);
            for shared in self.all_shared_for_provider(provider).await {
                match live_turn::read(&shared, channel, after).await {
                    Ok(live) => turns.extend(live),
                    Err(detail) => unreadable = Some(detail),
                }
            }
            (turns, unreadable)
        }
        #[cfg(not(unix))]
        {
            let _ = (provider, channel, after);
            (Vec::new(), None)
        }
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
#[path = "health/registry_tests.rs"]
mod tests;
