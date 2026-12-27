use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Instant;

use poise::serenity_prelude as serenity;
use serde::Serialize;
use serenity::ChannelId;

use super::SharedData;
use crate::domain::bot_role::UtilityBotRole;
use crate::services::provider::ProviderKind;

pub(crate) use adk_engine::services::discord::health::{health_port, state};

pub(in crate::services::discord) mod boot_hold;
mod channel_clear;
mod consumer_ports;
mod e2e_cells;
pub(super) use consumer_ports::registry_for;
pub(crate) use consumer_ports::resume_ports;
mod headless_turn;
pub(in crate::services::discord) mod mailbox;
mod provider_probe;
mod provider_reasons;
pub(crate) use provider_reasons::{PROVIDER_BARE_REASONS, PROVIDER_COUNTED_REASONS};
mod recovery;
mod redaction;
mod reply_bots;
pub(crate) mod role_expected;
pub(crate) mod runtime_registry;
pub(crate) use channel_clear::ChannelClearError;
mod runtime_resolve;
mod session_enrichment;
mod snapshot;
#[cfg(test)]
pub(crate) mod test_support;
mod thread_turn;
mod transcript_binding_stall;
pub(crate) mod waiting_inputs;
pub(crate) use thread_turn::ThreadTurnRuntime;
mod relay_snapshot;
pub(in crate::services) mod turn_deliver;
mod unbound_owners;
pub(in crate::services::discord) use super::shared_state::health_ports::UnboundRuntimeSnapshot;

mod presence_unknown;
#[cfg(all(test, unix))]
pub(crate) use super::turn_presence::supervisor::tests::seed_long_unknown_for_tests;
#[cfg(test)]
pub(crate) use super::turn_presence::supervisor::tests::seed_presence_for_tests;
pub(crate) use super::turn_presence::supervisor::{status as turn_presence_status, turn_busy};
#[cfg(test)]
pub use crate::domain::human_input::{HumanInputDelivery, HumanInputError};
pub(crate) use crate::services::discord::outbound::send_api::handle_send;
pub(crate) use crate::services::discord::outbound::send_gate::ManualOutboundOptions;
#[allow(unused_imports)]
pub use crate::services::discord::outbound::send_gate::is_allowed_send_source_for;
pub(crate) use headless_turn::HttpStart;
pub use headless_turn::start_headless_agent_turn;
pub use mailbox::purge_idle_channel_mailbox_registry_entry;
pub(crate) use presence_unknown::attach_turn_presence_unknown;
#[cfg(test)]
pub(crate) use recovery::TOKEN_SUPERSEDED_PATH;
#[allow(unused_imports)]
pub(crate) use recovery::self_watchdog;
#[allow(unused_imports)]
pub use recovery::{
    HardStopRuntimeResult, PendingQueueSnapshot, PostCancelDrainOutcome, ProviderMailboxState,
    RuntimeTurnStopResult, finish_cancelled_provider_channel_mailbox,
    provider_channel_mailbox_state, schedule_pending_queue_drain_after_cancel,
    snapshot_pending_queue_state, spawn_watchdog,
    stop_providerless_runtime_turn_preserving_watcher_strict_ownership,
    stop_runtime_turn_preserving_watcher,
};
pub(crate) use recovery::{
    channel_has_active_turn, resume_runtime_for_channel, stop_channel_runtime,
};
pub(crate) use recovery::{judge_provider_channel_stop, stop_judged_provider_channel};
#[cfg(test)]
pub(crate) use runtime_resolve::owner_runtime_for_tests;
#[cfg(all(test, unix))]
pub(crate) use transcript_binding_stall::o_verdict_for_tests;
#[cfg(all(test, unix))]
pub(crate) use turn_deliver::inject_tests::{
    BusyChannel, HostedReadyChannel, claim_kinded, end_turn, hold_busy_channel, inject_hook,
    queue_texts, register_inject_runtime, register_inject_runtime_for_provider,
    start_without_gateway,
};
pub use turn_deliver::{HumanInputRequest, deliver_human_input};
pub(crate) use turn_deliver::{deliver_with_reply, preflight_human_input};
#[cfg(test)]
pub(crate) use turn_deliver::{register_bot_auth_for_tests, set_human_input_auth_for_tests};
mod routine_delivery;
pub(crate) use routine_delivery::read_thread_parent;
#[cfg(test)]
pub(crate) use routine_delivery::routine_http_target;
pub(crate) mod routine_ports;
pub use runtime_resolve::resolve_bot_http;
use runtime_resolve::resolve_direct_channel_shared;
pub(crate) use runtime_resolve::{resolve_intake_worker_runtime, resolve_utility_bot_http};
#[allow(unused_imports)]
pub use snapshot::{
    DiscordHealthSnapshot, HealthStatus, WatcherStateSnapshot, build_health_snapshot,
    build_public_health_snapshot,
};

#[derive(Clone)]
pub(super) struct ProviderEntry {
    pub(super) name: String,
    pub(super) shared: Arc<SharedData>,
    pub(super) role: ProviderRuntimeRole,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ProviderRuntimeRole {
    Gateway,
    Standby,
    Worker,
}

impl ProviderRuntimeRole {
    pub(super) fn requires_gateway_connection(self) -> bool {
        matches!(self, Self::Gateway)
    }
}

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

pub struct HealthRegistry {
    providers: Arc<tokio::sync::Mutex<Vec<ProviderEntry>>>,
    registrations: AtomicU64,
    started_at: Instant,
    discord_http: tokio::sync::Mutex<Vec<(String, Arc<serenity::Http>)>>,
    utility_bots: [UtilityBotRuntime; UtilityBotRole::ALL.len()],
    reply_bots: std::sync::OnceLock<std::collections::BTreeMap<String, Arc<UtilityBotClient>>>,
}

struct UtilityBotRuntime {
    role: UtilityBotRole,
    client: std::sync::Mutex<Arc<UtilityBotClient>>,
}

#[derive(Default)]
struct UtilityBotClient {
    http: Option<Arc<serenity::Http>>,
    user_id: tokio::sync::OnceCell<u64>,
}

impl UtilityBotClient {
    fn with_http(http: Arc<serenity::Http>) -> Arc<Self> {
        Arc::new(Self {
            http: Some(http),
            ..Default::default()
        })
    }

    fn for_token(clients: &mut HashMap<String, Arc<Self>>, token: String) -> Arc<Self> {
        clients
            .entry(format!("Bot {token}"))
            .or_insert_with_key(|token| {
                let http = adk_runtime::services::discord_http::build_serenity_http(token);
                Self::with_http(Arc::new(http))
            })
            .clone()
    }

    async fn resolve_id(&self) -> UtilityBotUserIdResolution {
        match self
            .user_id
            .get_or_try_init(|| async {
                let http = self
                    .http
                    .as_ref()
                    .ok_or(UtilityBotUserIdResolution::Unconfigured)?;
                adk_runtime::services::discord_http::admitted(http.get_current_user())
                    .await
                    .map(|user| user.id.get())
                    .map_err(|_| UtilityBotUserIdResolution::Unavailable)
            })
            .await
        {
            Ok(id) => UtilityBotUserIdResolution::Resolved(*id),
            Err(reason) => reason,
        }
    }
}

impl UtilityBotRuntime {
    fn client(&self) -> std::sync::MutexGuard<'_, Arc<UtilityBotClient>> {
        self.client
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn new(role: UtilityBotRole) -> Self {
        Self {
            role,
            client: Default::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UtilityBotUserIdResolution {
    Resolved(u64),
    Unconfigured,
    Unavailable,
}

impl UtilityBotUserIdResolution {
    pub(crate) fn user_id(self) -> Option<u64> {
        match self {
            Self::Resolved(user_id) => Some(user_id),
            Self::Unconfigured | Self::Unavailable => None,
        }
    }
}

fn agy_gateway_restarting(shared: &SharedData) -> bool {
    shared.restart.shutting_down.load(Ordering::Acquire)
        || shared.restart.restart_pending.load(Ordering::Acquire)
}

impl HealthRegistry {
    pub fn new() -> Self {
        super::tui_prompt_relay::install_observer_publication();
        Self {
            providers: Arc::default(),
            registrations: AtomicU64::new(0),
            started_at: Instant::now(),
            discord_http: tokio::sync::Mutex::new(Vec::new()),
            utility_bots: UtilityBotRole::ALL.map(UtilityBotRuntime::new),
            reply_bots: Default::default(),
        }
    }

    fn utility_bot(&self, role: UtilityBotRole) -> &UtilityBotRuntime {
        &self.utility_bots[role as usize]
    }

    pub(crate) async fn utility_bot_http_clone(
        &self,
        role: UtilityBotRole,
    ) -> Option<Arc<serenity::Http>> {
        self.utility_bot(role).client().http.clone()
    }

    #[cfg(test)]
    pub(crate) async fn set_utility_bot_http_for_tests(
        &self,
        role: UtilityBotRole,
        http: Arc<serenity::Http>,
    ) {
        *self.utility_bot(role).client() = UtilityBotClient::with_http(http);
    }

    #[cfg(test)]
    pub(crate) async fn set_utility_bot_user_id_for_tests(&self, role: UtilityBotRole, id: u64) {
        self.utility_bot(role).client().user_id.set(id).unwrap();
    }

    pub(crate) async fn command_http_clone(&self) -> Option<Arc<serenity::Http>> {
        self.utility_bot_http_clone(UtilityBotRole::Command).await
    }

    pub(crate) async fn register_standby(&self, name: String, shared: Arc<SharedData>) {
        self.register_with_role(name, shared, ProviderRuntimeRole::Standby)
            .await;
    }

    pub(crate) async fn register_worker(&self, name: String, shared: Arc<SharedData>) {
        self.register_with_role(name, shared, ProviderRuntimeRole::Worker)
            .await;
    }

    pub(crate) async fn all_providers_are_standby(&self) -> bool {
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

    pub(crate) async fn register(&self, name: String, shared: Arc<SharedData>) {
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

    pub(crate) async fn shared_for_provider_on_channel(
        &self,
        provider: &ProviderKind,
        channel_id: ChannelId,
    ) -> Option<Arc<SharedData>> {
        resolve_direct_channel_shared(self, channel_id, provider)
            .await
            .ok()
    }

    #[cfg(unix)]
    pub(crate) async fn agy_recorded_input_readiness_by(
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
                super::router::agy_recorded_input_readiness(&shared, channel)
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

    pub(crate) async fn registered_token_hashes(&self, provider: &ProviderKind) -> Vec<String> {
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

    pub(super) async fn register_http(&self, provider: String, http: Arc<serenity::Http>) {
        self.discord_http.lock().await.push((provider, http));
    }

    pub async fn init_bot_tokens(&self) {
        let mut clients = HashMap::new();
        for runtime in &self.utility_bots {
            let bot_name = runtime.role.alias();
            let Some(token) = crate::credential::read_utility_bot_token(runtime.role) else {
                continue;
            };
            *runtime.client() = UtilityBotClient::for_token(&mut clients, token);
            let ts = chrono::Local::now().format("%H:%M:%S");
            let emoji = runtime.role.log_emoji();
            tracing::info!("  [{ts}] {emoji} {bot_name} bot loaded for /api/discord/send routing");
        }
    }

    pub async fn utility_bot_user_id(&self, role: UtilityBotRole) -> Option<u64> {
        self.utility_bot_user_id_resolution(role).await.user_id()
    }

    pub(crate) async fn utility_bot_user_id_resolution(
        &self,
        role: UtilityBotRole,
    ) -> UtilityBotUserIdResolution {
        let client = self.utility_bot(role).client().clone();
        client.resolve_id().await
    }
}

#[cfg(test)]
#[path = "health/registry_tests.rs"]
mod tests;
