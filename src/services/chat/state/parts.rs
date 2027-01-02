#[path = "parts/catch_up_retry.rs"]
pub mod catch_up_retry;
#[path = "parts/channel.rs"]
pub mod channel;
pub use channel::ChannelCache;
#[path = "parts/g7_host.rs"]
mod g7_host;
#[path = "../status/lease.rs"]
pub mod gateway_lease_diagnostics;
#[path = "parts/health_ports.rs"]
pub mod health_ports;
#[path = "parts/outbound.rs"]
pub mod outbound;
#[path = "router_ports.rs"]
mod router_ports;
#[path = "parts/selector_cwd.rs"]
pub mod selector_cwd;
pub use router_ports::{ManagedReset, PortFuture, ReplayIo, SeedBlocked, TurnIo};

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};

use super::cards::{CardEnsureError, TaskCardEvent};
use super::state::HealthRegistry;
use crate::services::routines::discord_port::{OpenThread, RoutineInputTarget};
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

pub type ManualDeliveryAttempt = Result<(&'static str, String), (&'static str, String)>;

pub enum ManualSend {
    BeforePost(&'static str, String),
    BotUnavailable(&'static str, String),
    Answered(&'static str, String),
    SendFailed(&'static str, String),
}

impl ManualSend {
    pub fn attempt(self) -> ManualDeliveryAttempt {
        match self {
            Self::BeforePost(status, body) | Self::BotUnavailable(status, body) => {
                Err((status, body))
            }
            Self::Answered(status, body) => Ok((status, body)),
            Self::SendFailed(status, detail) => {
                let error = format!("Discord send failed: {detail}");
                let body = serde_json::json!({"ok": false, "error": error});
                Ok((status, body.to_string()))
            }
        }
    }

    pub fn reply(self) -> (&'static str, String) {
        self.attempt().unwrap_or_else(std::convert::identity)
    }
}

use crate::domain::{bot_role::UtilityBotRole, outbound::key::ManualOutboundDeliveryId};
use crate::services::chat::command_audit::CommandActor;
use crate::services::routines::discord_port::RoutineBotHttpResult;

type DeleteMessagePort = for<'a> fn(
    &'a HealthRegistry,
    &'a str,
    ChannelId,
    MessageId,
) -> PortFuture<'a, Result<(), String>>;
type EditDelegationPort = for<'a> fn(
    &'a HealthRegistry,
    &'a crate::services::agents::delegation::DelegationOrigin,
    u64,
    &'a serde_json::Value,
) -> PortFuture<'a, Result<(), String>>;
type HandoffPort = for<'a> fn(
    &'a HealthRegistry,
    &'a sqlx::PgPool,
    (&'a str, &'a str, &'a str, &'a str),
    Option<ManualOutboundDeliveryId<'a>>,
    CommandActor,
    String,
) -> PortFuture<'a, ManualSend>;

pub struct RegistryPorts {
    pub clients: Box<dyn std::any::Any + Send + Sync>,
    pub api_timestamps: Arc<dashmap::DashMap<ChannelId, tokio::time::Instant>>,
    pub runtime: RuntimePorts,
    pub init: fn(&HealthRegistry),
    pub reply: fn(&HealthRegistry, &crate::config::Config),
    pub identity: fn(&HealthRegistry, UtilityBotRole) -> PortFuture<'_, UtilityBotUserIdResolution>,
    pub messenger: fn(ChannelId) -> RegistryMessenger,
}

#[derive(Clone, Copy)]
pub struct RegistryMessenger {
    pub routine: for<'a> fn(&'a HealthRegistry, &'a str) -> PortFuture<'a, RoutineBotHttpResult>,
    pub channel: for<'a> fn(&'a HealthRegistry, &'a str) -> PortFuture<'a, Result<TurnIo, String>>,
    pub delete: DeleteMessagePort,
    pub edit_delegation: EditDelegationPort,
    pub handoff: HandoffPort,
}
pub struct RoutineOwner {
    pub io: crate::services::chat::shared_state::TurnIo,
    pub owner: Arc<dyn Send + Sync>,
    pub target: Box<dyn FnOnce(Box<OpenThread>) -> RoutineInputTarget + Send + Sync>,
}
pub type NoticeSender =
    Box<dyn Fn(ChannelId, String) -> PortFuture<'static, Result<MessageId, String>> + Send + Sync>;

pub struct ReceivedMessage<'a> {
    pub turn: TurnMessage<'a>,
    pub text: std::borrow::Cow<'a, str>,
    pub attachments: Vec<AttachmentDescriptor>,
}

pub struct OriginalInput {
    pub author: UserId,
    pub text: String,
    pub attachments: Vec<AttachmentDescriptor>,
    pub quote: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentDescriptor {
    pub filename: String,
    pub url: String,
}

use crate::domain::channel::{ChannelMessage, MarkedMessage};
use crate::domain::ids::{ChannelId, MessageId, UserId};
use crate::domain::outbound::OutboundDelivery;
use crate::services::cluster::attachment_transfer::{
    AttachmentMessageIdentity, store::ReadError, uploads::PendingUploads,
};

#[derive(Clone)]
pub(super) struct ClaudeTurn {
    pub shared: std::sync::Weak<SharedData>,
    pub input: u64,
    pub user: u64,
    pub cancel: Arc<crate::services::provider::CancelToken>,
    pub model: Option<String>,
    pub session: String,
}

#[derive(Default)]
pub struct RuntimeHttpCache {
    pub(super) claude_turns: Arc<dashmap::DashMap<ChannelId, ClaudeTurn>>,
    pub(in crate::services::chat) routine_identity: Arc<()>,
    pub(super) archived_cards: dashmap::DashMap<String, super::pg_wakeup::Subscription>,
    pub gateway: tokio::sync::OnceCell<Connection>,
    pub cached_bot_token: tokio::sync::OnceCell<String>,
}
pub struct Connection {
    #[cfg(any(test, feature = "test-support"))]
    pub reactions: Arc<dyn OutboundDelivery>,
    pub channels: ChannelCache,
    pub client: Box<dyn std::any::Any + Send + Sync>,
}
impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection").finish_non_exhaustive()
    }
}
impl RuntimeHttpCache {
    pub fn channel_cache(&self) -> Option<ChannelCache> {
        self.gateway.get().map(|ctx| ctx.channels.clone())
    }
}

use crate::domain::provider::{Feature, ProviderDescriptor, ProviderInput, ProviderKind};

use super::grant_fence::{GrantFence, GrantGate, ShutdownChange};
use super::turn_admission::TurnMessage;
use super::{ModelPickerPendingState, SharedData};

#[cfg(unix)]
pub use super::native_owners::ChannelOwners;

type PrepareAttachmentsPort = for<'a> fn(
    Option<&'a sqlx::PgPool>,
    AttachmentMessageIdentity,
    &'a [AttachmentDescriptor],
) -> PortFuture<'a, Result<PendingUploads, ReadError>>;
type DeliverCardPort = for<'a> fn(
    &'a Arc<SharedData>,
    &'a str,
    ChannelId,
    &'a TaskCardEvent,
) -> PortFuture<'a, Result<(), CardEnsureError>>;
type DrawCardPort = for<'a> fn(
    &'a RuntimeHttpCache,
    &'a sqlx::PgPool,
    &'a str,
    &'a crate::db::chat_cards::Card,
) -> PortFuture<'a, Result<(), String>>;
type ProviderSenderPort = for<'a> fn(
    &'a SharedData,
    &'a str,
    ChannelId,
) -> PortFuture<'a, Option<Result<NoticeSender, String>>>;

#[derive(Clone, Copy, Default)]
pub struct HistoryFloor {
    pub human: u64,
    pub(in crate::services::chat) bot: u64,
}

pub type BotPort<A, T> = for<'a> fn(&'a RuntimeHttpCache, A) -> PortFuture<'a, T>;
type OpenThreadPort = for<'a> fn(
    &'a RuntimeHttpCache,
    ChannelId,
    String,
    ThreadOpen,
) -> PortFuture<'a, Result<ChannelId, (u16, String)>>;
type OutboundPort = fn(&SharedData, Option<&str>) -> Option<Arc<dyn OutboundDelivery>>;

impl SharedData {
    pub fn require_input(&self, provider: &ProviderKind, input: ProviderInput) -> Feature<()> {
        (self.runtime_ports.provider_descriptor)(provider)?.require(input)
    }
}

#[derive(Clone, Copy)]
pub struct RuntimePorts {
    pub provider_descriptor: fn(&ProviderKind) -> Feature<&'static ProviderDescriptor>,
    pub refresh_writers: for<'a> fn(
        &'a Arc<SharedData>,
        &'a ProviderKind,
        Option<&'a crate::services::tui_o::shadow::tap::TuiOConfig>,
    ) -> PortFuture<'a, ()>,
    pub prepare_owner: fn(&SharedData) -> PortFuture<'_, bool>,
    pub steer_waiting: fn(&Arc<SharedData>, ChannelId) -> PortFuture<'_, bool>,
    pub prepare_attachments: PrepareAttachmentsPort,
    pub queue_reaction_failed:
        for<'a> fn(ChannelId, &'a Arc<SharedData>, MessageId) -> PortFuture<'a, bool>,
    pub routine_owner: fn(&RuntimeHttpCache) -> Option<RoutineOwner>,
    #[cfg(unix)]
    pub start_observing: fn(),
    #[cfg(unix)]
    pub observe: fn(&Arc<SharedData>, ChannelId, &std::path::Path),
    pub messenger: fn(ChannelId) -> Messenger,
}

#[derive(Clone, Copy)]
pub enum ThreadOpen {
    Session,
    Routine { private: bool, strict: bool },
}

pub type PostUrl = fn(Option<u64>, ChannelId, Option<MessageId>) -> String;

#[derive(Clone, Copy)]
pub struct Messenger {
    pub post_url: PostUrl,
    pub fallback_notice: fn(&RuntimeHttpCache) -> Option<NoticeSender>,
    pub deliver_card: DeliverCardPort,
    pub draw_card: DrawCardPort,
    pub provider_sender: ProviderSenderPort,
    pub outbound: OutboundPort,
    pub channel: fn(&RuntimeHttpCache, bool) -> Option<TurnIo>,
    pub message: BotPort<(ChannelId, MessageId), Result<ChannelMessage, String>>,
    pub marked_message: BotPort<MarkedMessage, Result<Option<MessageId>, (String, bool)>>,
    pub thread_starter: BotPort<(ChannelId, ChannelId, MessageId), Option<String>>,
    pub original: BotPort<(ChannelId, MessageId), Result<OriginalInput, &'static str>>,
    pub user_name: BotPort<UserId, Option<String>>,
    pub safety_refused: fn(&RuntimeHttpCache, u64, &str),
    pub archive_threads: fn(&RuntimeHttpCache, ChannelId),
    pub safety_reset: fn(u64) -> Option<PortFuture<'static, ()>>,
    pub typing: BotPort<ChannelId, Result<(), String>>,
    pub open_thread: OpenThreadPort,
    pub close_thread: BotPort<ChannelId, Result<(), String>>,
}

pub struct SessionOverrideState {
    pub model_overrides: dashmap::DashMap<ChannelId, String>,
    pub model_session_reset_pending: dashmap::DashSet<ChannelId>,
    pub model_picker_pending: dashmap::DashMap<MessageId, ModelPickerPendingState>,
}

pub type IntakeStamp = (std::time::Instant, bool, Option<tokio::time::Instant>);
#[derive(Default)]
pub struct LiveIntakes {
    pub(in crate::services::chat) channels: dashmap::DashMap<ChannelId, ChannelIntakes>,
    pub(in crate::services::chat) last_sweep: std::sync::Mutex<Option<std::time::Instant>>,
}

#[derive(Default)]
pub(in crate::services::chat) struct ChannelIntakes {
    pub(in crate::services::chat) messages: std::collections::BTreeMap<MessageId, IncomingMessage>,
    pub(in crate::services::chat) transfer: Option<tokio::sync::watch::Sender<()>>,
    pub(in crate::services::chat) routing: usize,
    pub(in crate::services::chat) deferred: bool,
}

#[derive(Default)]
pub(in crate::services::chat) struct IncomingMessage {
    pub(in crate::services::chat) pending: Vec<tokio::sync::watch::Sender<()>>,
    pub(in crate::services::chat) receiver: Option<(String, ProviderKind, std::time::Instant)>,
}

impl ChannelIntakes {
    pub(in crate::services::chat) fn idle(&self) -> bool {
        self.messages.is_empty() && self.transfer.is_none()
    }
}

impl LiveIntakes {
    pub(in crate::services::chat) async fn transfer(
        &self,
        channel: ChannelId,
    ) -> Option<IntakeTransfer<'_>> {
        loop {
            let mut earlier = {
                let mut entry = self.channels.entry(channel).or_default();
                if entry.routing != 0 {
                    entry.deferred = true;
                    return None;
                }
                if let Some(transfer) = &entry.transfer {
                    transfer.subscribe()
                } else {
                    entry.deferred = false;
                    entry.transfer = Some(tokio::sync::watch::channel(()).0);
                    return Some(IntakeTransfer(self, channel));
                }
            };
            let _ = earlier.changed().await;
        }
    }
}

pub(in crate::services::chat) struct IntakeTransfer<'a>(&'a LiveIntakes, ChannelId);

impl Drop for IntakeTransfer<'_> {
    fn drop(&mut self) {
        self.0.channels.remove_if_mut(&self.1, |_, entry| {
            entry.transfer.take();
            entry.idle()
        });
    }
}

const COMMAND_REPORT_TTL: std::time::Duration = std::time::Duration::from_secs(1800);

struct CommandReport {
    owner: UserId,
    created: std::time::Instant,
    body: String,
}

#[derive(Default)]
pub struct DispatchRoutingState {
    command_reports: dashmap::DashMap<(ChannelId, MessageId), CommandReport>,
    admissions: dashmap::DashMap<u64, Arc<tokio::sync::RwLock<()>>>,
    pub intake_dedup: dashmap::DashMap<String, IntakeStamp>,
    pub live_intakes: Arc<LiveIntakes>,
}

impl DispatchRoutingState {
    pub(in crate::services::chat) fn with_live_intakes(live_intakes: Arc<LiveIntakes>) -> Self {
        Self {
            live_intakes,
            ..Self::default()
        }
    }

    pub fn store_command_report(&self, key: (ChannelId, MessageId), owner: UserId, body: String) {
        self.command_reports
            .retain(|_, report| report.created.elapsed() < COMMAND_REPORT_TTL);
        self.command_reports.insert(
            key,
            CommandReport {
                owner,
                created: std::time::Instant::now(),
                body,
            },
        );
    }

    pub fn command_report(&self, key: (ChannelId, MessageId)) -> Option<(UserId, String)> {
        self.command_reports
            .get(&key)
            .filter(|report| report.created.elapsed() < COMMAND_REPORT_TTL)
            .map(|report| (report.owner, report.body.clone()))
    }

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
    pub deferred_hook_channels: dashmap::DashMap<ChannelId, Arc<super::queue::BackstopSlot>>,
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
    pub(in crate::services::chat) fn restart_held(&self, channel: ChannelId) -> bool {
        self.restart.restoring_inputs.load(Ordering::Acquire)
            || self.channel_restart_recovery_pending(channel)
            || self.restart.restart_pending.load(Ordering::Acquire)
    }

    pub(in crate::services::chat) fn delivery_ready(&self, channel: ChannelId) -> bool {
        !self.restart.shutting_down.load(Ordering::Acquire) && !self.restart_held(channel)
    }

    pub(in crate::services::chat) async fn joins_turn(&self, channel: u64) -> bool {
        if self.restart_held(channel.into()) {
            return false;
        }
        match &self.pg_pool {
            Some(pool) => {
                crate::db::agents::can_join_turn(pool, channel, self.provider.as_str()).await
            }
            None => true,
        }
    }

    pub(in crate::services::chat) fn live_input_ready(&self, channel: ChannelId) -> bool {
        let ready = self.delivery_ready(channel);
        if !ready {
            self.note_live_history(channel);
        }
        ready
    }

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

    pub fn trace_restart_stage(
        &self,
        channel: ChannelId,
        work: RestartWork,
        status: &'static str,
        reason: &'static str,
    ) {
        let stage = match work {
            RestartWork::Owner => "Owner",
            RestartWork::History => "History",
            RestartWork::Queue => "Queue",
        };
        tracing::info!(
            channel = channel.get(),
            provider = self.provider.as_str(),
            generation = self.restart.current_generation,
            boot_ms = self.restart.recovery_started_at.elapsed().as_millis() as u64,
            stage,
            status,
            reason,
            "[restart] channel boot stage"
        );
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
                if work == RestartWork::Owner && parts.contains(&work) {
                    self.trace_restart_stage(channel, work, "complete", "");
                }
                parts.retain(|part| *part != work);
                parts.is_empty()
            })
            .is_some()
            && self.mailbox_peek(channel).is_some()
        {
            super::queue::backstop::schedule_recovered_queue_kick(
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
#[path = "parts/restart_lifecycle_tests"]
pub(in crate::services::chat) mod restart_lifecycle_tests {

    use std::sync::atomic::Ordering;

    #[tokio::test]
    async fn shutdown_reader_observes_live_writer_and_clone() {
        let shared = super::super::discord_fixture::make_shared_data_for_tests();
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

        let shared = super::super::discord_fixture::make_shared_data_for_tests();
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
}

pub fn should_archive(provider: &ProviderKind, previous: Option<&str>, next: Option<&str>) -> bool {
    let uuid = |id: &str| uuid::Uuid::parse_str(id.trim()).ok();
    let Some(old) = previous.map(str::trim).filter(|id| !id.is_empty()) else {
        return false;
    };
    cfg!(unix)
        && provider
            .descriptor()
            .is_ok_and(|entry| entry.archives_replaced_session_threads)
        && !next
            .is_some_and(|id| old == id.trim() || uuid(old).is_some_and(|a| Some(a) == uuid(id)))
}
impl SharedData {
    pub fn archive_replaced_session(
        &self,
        provider: &ProviderKind,
        channel: ChannelId,
        (previous, next): (Option<&str>, Option<&str>),
    ) {
        if should_archive(provider, previous, next) {
            (self.messenger(channel).archive_threads)(&self.http, channel);
        }
    }
}
