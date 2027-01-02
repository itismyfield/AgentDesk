use crate::services::chat::shared_state::RuntimeHttpCache;
#[cfg(any(test, feature = "test-support"))]
pub mod test_fixture;
#[cfg(any(test, feature = "test-support"))]
#[path = "state/parts_rest_hook_test_support.rs"]
pub mod test_rest;

pub type HealthRegistry =
    super::status::registry::HealthRegistry<Arc<SharedData>, shared_state::RegistryPorts>;
pub(super) type ProviderEntry = super::status::registry::ProviderEntry<Arc<SharedData>>;
use super::shared_state::catch_up_retry::CatchUpRetryState;
use super::status::relay_state::{coord::RelayState, lease::DeliveryLeaseCell};
use super::{
    Arc, ChannelId, ChannelMailboxHandle, DiscordBotSettings, DispatchRoutingState, EngineRuntime,
    RestartLifecycle, SessionOverrideState, marks, shared_state, turn_completion_events,
};
#[cfg(any(test, feature = "test-support"))]
use super::{ChannelMailboxRegistry, CoreState, ProviderKind};
use crate::services::channel_roles::config_projection::{
    known_thread_parent, remember_thread_parent,
};
use crate::services::cluster::attachment_transfer::uploads::PendingUploads;
use crate::services::turn_orchestrator::{ChannelMailboxSnapshot, MailboxUnreachable};

#[cfg(all(unix, any(test, feature = "test-support")))]
pub type AttachRestartedHostedSource =
    for<'a> fn(
        &'a sqlx::PgPool,
        &'a crate::db::dispatched_sessions::hosted_execution::HostedObservation,
        u64,
        &'a (dyn crate::services::session_host::HostedExecutionReader + Sync),
    )
        -> shared_state::PortFuture<'a, super::recovery::hosted_attach::HostedSourceAttach>;

pub struct SharedData {
    pub engine: Arc<EngineRuntime>,
    pub prior_selector_cwds: shared_state::selector_cwd::PriorSelectorCwds,
    pub settings: tokio::sync::RwLock<DiscordBotSettings>,
    pub api_timestamps: Arc<dashmap::DashMap<ChannelId, tokio::time::Instant>>,
    pub tmux_relay_coords: Arc<dashmap::DashMap<ChannelId, Arc<RelayState>>>,
    pub restart: RestartLifecycle,
    pub dispatch: DispatchRoutingState,
    pub bot_connected: std::sync::atomic::AtomicBool,
    pub overrides: SessionOverrideState,
    pub last_message_ids: dashmap::DashMap<ChannelId, u64>,
    pub catch_up_retry_pending: dashmap::DashMap<ChannelId, CatchUpRetryState>,
    pub catch_up_scan_in_progress: dashmap::DashMap<ChannelId, (bool, Option<CatchUpRetryState>)>,
    pub receiver_gate: Arc<crate::services::tui_o::ownership::OwnershipGate>,
    pub tenure_gate: super::gateway_tenure::TenureCell,
    pub http: RuntimeHttpCache,
    pub token_hash: String,
    pub health_registry: std::sync::Weak<HealthRegistry>,
    pub known_slash_commands: tokio::sync::OnceCell<std::collections::HashSet<String>>,
    pub turn_completion_events:
        tokio::sync::broadcast::Sender<turn_completion_events::TurnCompletionEvent>,
    pub turn_view_reconciler: marks::TurnViewReconciler,
    #[cfg(any(test, feature = "test-support"))]
    pub owner_wake: fn(&Arc<SharedData>, ChannelId),
    #[cfg(all(unix, any(test, feature = "test-support")))]
    pub attach_restarted_hosted_source: Option<AttachRestartedHostedSource>,
    pub runtime_ports: shared_state::RuntimePorts,
}

impl std::ops::Deref for SharedData {
    type Target = EngineRuntime;

    fn deref(&self) -> &Self::Target {
        &self.engine
    }
}

impl crate::services::tui_prompt_dedupe::hosted_source::AdoptionRuntime for SharedData {
    fn pg_pool(&self) -> Option<&sqlx::PgPool> {
        self.pg_pool.as_ref()
    }

    fn token_hash(&self) -> &str {
        &self.token_hash
    }

    async fn execution_alive(
        &self,
        record: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
    ) -> bool {
        crate::services::session_host::registry::execution_alive(record).await
    }
}

#[cfg(any(test, feature = "test-support"))]
impl std::ops::DerefMut for SharedData {
    fn deref_mut(&mut self) -> &mut Self::Target {
        Arc::get_mut(&mut self.engine).expect("fixture runtime must have a single owner")
    }
}

#[cfg(any(test, feature = "test-support"))]
impl SharedData {
    pub fn queue_fixture_parts(&self) -> (&ChannelMailboxRegistry, &str) {
        (&self.mailboxes, &self.token_hash)
    }

    pub fn set_token_hash_for_test(&mut self, hash: &str) {
        self.token_hash = hash.to_string();
    }
}

impl SharedData {
    pub async fn return_intake_input(
        &self,
        channel_id: ChannelId,
        (uploads, was_cleared): (PendingUploads, Option<bool>),
    ) -> bool {
        let mut data = self.core.lock().await;
        let Some(session) = data.sessions.get_mut(&channel_id) else {
            let (channel_id, lost) = (channel_id.get(), uploads.len());
            tracing::warn!(
                channel_id,
                lost,
                "no session to return a refused intake's input to"
            );
            return false;
        };
        if was_cleared.is_some() && session.cleared {
            return true;
        }
        session.pending_uploads.splice(0..0, uploads);
        session.cleared |= was_cleared.unwrap_or(false);
        true
    }

    pub async fn channel_fast_mode_setting(&self, channel_id: ChannelId) -> Option<bool> {
        let settings = self.settings.read().await;
        settings
            .channel_fast_modes
            .get(&channel_id.get().to_string())
            .or_else(|| {
                known_thread_parent(channel_id)
                    .map(ChannelId::new)
                    .and_then(|parent| settings.channel_fast_modes.get(&parent.get().to_string()))
            })
            .copied()
    }

    pub async fn feature_settings_channel_id(
        self: &Arc<Self>,
        channel_id: ChannelId,
        parent_id: Option<ChannelId>,
    ) -> ChannelId {
        if let Some(parent) = parent_id {
            remember_thread_parent(channel_id, parent);
        }
        let settings = self.settings.read().await;
        if settings
            .channel_fast_modes
            .contains_key(&channel_id.get().to_string())
        {
            channel_id
        } else {
            parent_id.unwrap_or(channel_id)
        }
    }

    pub fn queue_persistence_context(
        &self,
        provider: &crate::domain::provider::ProviderKind,
    ) -> crate::services::turn_orchestrator::QueuePersistenceContext {
        crate::services::turn_orchestrator::QueuePersistenceContext::new(
            provider,
            &self.token_hash,
            None,
        )
    }

    pub fn mailbox(&self, channel_id: ChannelId) -> ChannelMailboxHandle {
        self.mailboxes.handle(channel_id)
    }

    pub fn mailbox_peek(&self, channel_id: ChannelId) -> Option<ChannelMailboxHandle> {
        self.mailboxes.peek(channel_id)
    }

    pub async fn turn_notification_recipient(
        self: &Arc<Self>,
        channel: ChannelId,
        requested_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Option<u64> {
        let turn = super::mailbox_snapshot(self, channel).await;
        let requester = if turn.active_turn_kind.is_background()
            || turn
                .turn_started_at
                .zip(requested_at)
                .is_some_and(|(start, at)| start > at)
        {
            None
        } else if let Some(owner) = turn.active_request_owner {
            Some(owner)
        } else {
            #[cfg(unix)]
            {
                self.restarted_turn(channel.get(), &turn)
                    .await
                    .and_then(|turn| turn.requester())
            }
            #[cfg(not(unix))]
            {
                None
            }
        };
        let settings = self.settings.read().await;
        requester
            .map(|id| id.get())
            .filter(|id| settings.allows_human_input(*id) && !settings.allowed_bot_ids.contains(id))
            .or(settings.owner_user_id)
            .filter(|id| *id != 0)
    }

    pub async fn observed_mailbox(
        &self,
        channel: ChannelId,
    ) -> Result<Option<ChannelMailboxSnapshot>, MailboxUnreachable> {
        let mailbox = self.mailbox_peek(channel);
        let snapshot = match &mailbox {
            Some(mailbox) => Some(
                tokio::time::timeout(std::time::Duration::from_secs(2), mailbox.try_snapshot())
                    .await
                    .map_err(|_| MailboxUnreachable)??,
            ),
            None => None,
        };
        match (mailbox, self.mailbox_peek(channel)) {
            (None, None) => Ok(None),
            (Some(before), Some(current)) if before.same_actor(&current) => Ok(snapshot),
            _ => Err(MailboxUnreachable),
        }
    }

    pub(super) async fn active_recorded_mailbox(
        &self,
        channel: u64,
    ) -> Result<Option<ChannelMailboxSnapshot>, String> {
        let id = std::num::NonZeroU64::new(channel).ok_or("agy destination is missing")?;
        let snapshot = self
            .observed_mailbox(id.into())
            .await
            .map_err(|_| "agy mailbox could not be observed")?;
        Ok(snapshot.filter(|snapshot| {
            snapshot.cancel_token.is_some()
                || snapshot.active_turn_nonce.is_some()
                || snapshot.active_user_message_id.is_some()
        }))
    }

    pub async fn has_active_recorded_mailbox(&self, channel: u64) -> Result<bool, String> {
        Ok(self.active_recorded_mailbox(channel).await?.is_some())
    }

    pub fn health_registry(&self) -> Option<Arc<HealthRegistry>> {
        self.health_registry.upgrade()
    }

    pub fn delivery_lease(&self, channel_id: ChannelId) -> Arc<DeliveryLeaseCell> {
        self.tmux_relay_coords
            .entry(channel_id)
            .or_default()
            .delivery_lease
            .clone()
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn make_shared_data_for_tests_with_ports(
    pg_pool: Option<sqlx::PgPool>,
    shutdown_remaining: Arc<std::sync::atomic::AtomicUsize>,
    runtime_ports: shared_state::RuntimePorts,
) -> Arc<SharedData> {
    super::runtime_store::allocate_process_generation_if_unset_for_tests();
    let tmux_relay_coords = Arc::new(dashmap::DashMap::new());
    let engine_runtime = EngineRuntime::new(ProviderKind::Claude, 9, pg_pool, Vec::new(), || {
        let core = tokio::sync::Mutex::new(CoreState {
            sessions: std::collections::HashMap::new(),
        });
        (core, ChannelMailboxRegistry::default())
    });
    Arc::new(SharedData {
        engine: engine_runtime,
        prior_selector_cwds: Default::default(),
        settings: Default::default(),
        api_timestamps: Default::default(),
        tmux_relay_coords,
        restart: RestartLifecycle {
            timer_woken: Default::default(),
            channel_recovery: Default::default(),
            boot_live_history: Default::default(),
            replay_restart: std::sync::OnceLock::new(),
            #[cfg(unix)]
            native_channel_owners: std::sync::OnceLock::new(),
            recovering_channels: dashmap::DashMap::new(),
            shutting_down: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            input_grants: Default::default(),
            intake_worker_lifecycle: Default::default(),
            current_generation: super::runtime_store::process_generation(),
            restoring_inputs: Default::default(),
            restart_pending: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            reconcile_done: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            deferred_hook_backlog: std::sync::atomic::AtomicUsize::new(0),
            deferred_hook_channels: dashmap::DashMap::new(),
            queue_transition_waiters: Default::default(),
            setting_commands: Default::default(),
            queue_release_waits: Default::default(),
            recovery_started_at: std::time::Instant::now(),
            recovery_duration_ms: std::sync::atomic::AtomicU64::new(0),
            global_active: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            global_finalizing: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            shutdown_remaining,
            shutdown_counted: std::sync::atomic::AtomicBool::new(false),
            shutdown_slot_consumed: std::sync::atomic::AtomicBool::new(false),
            gateway_waiter_cancellation: std::sync::Mutex::new(None),
            gateway_lease_diagnostics: Default::default(),
            gateway_handback_health: Arc::default(),
        },
        dispatch: DispatchRoutingState::default(),
        bot_connected: std::sync::atomic::AtomicBool::new(false),
        overrides: SessionOverrideState {
            model_overrides: dashmap::DashMap::new(),
            model_session_reset_pending: dashmap::DashSet::new(),
            model_picker_pending: dashmap::DashMap::new(),
        },
        last_message_ids: dashmap::DashMap::new(),
        catch_up_retry_pending: dashmap::DashMap::new(),
        catch_up_scan_in_progress: dashmap::DashMap::new(),
        receiver_gate: {
            let gate = Arc::new(crate::services::tui_o::ownership::OwnershipGate::default());
            gate.acquired();
            gate
        },
        tenure_gate: Default::default(),
        http: RuntimeHttpCache::default(),
        token_hash: crate::utils::discord::discord_token_hash("test-token"),
        health_registry: std::sync::Weak::new(),
        known_slash_commands: tokio::sync::OnceCell::new(),
        turn_completion_events: turn_completion_events::turn_completion_event_bus(),
        turn_view_reconciler: marks::TurnViewReconciler::default(),
        owner_wake: SharedData::wake_owner_drive,
        #[cfg(unix)]
        attach_restarted_hosted_source: None,
        runtime_ports,
    })
}

#[cfg(unix)]
impl SharedData {
    pub(in crate::services::chat) async fn native_episode(
        &self,
        key: super::finish::TurnKey,
    ) -> Result<Option<bool>, String> {
        let Some(owners) = self.restart.native_channel_owners.get() else {
            return Ok(None);
        };
        owners
            .episode(
                key.channel_id.get(),
                key.generation,
                key.user_msg_id,
                |nonce| key.matches_episode_nonce(Some(nonce)),
            )
            .await
    }
}

impl SharedData {
    pub fn messenger(&self, channel: ChannelId) -> shared_state::Messenger {
        (self.runtime_ports.messenger)(channel)
    }
}
