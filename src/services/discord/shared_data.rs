#[cfg(any(test, feature = "test-support"))]
pub(super) mod test_fixture;

use super::health::relay_state::{coord::RelayState, lease::DeliveryLeaseCell};
use super::shared_state::catch_up_retry::CatchUpRetryState;
use super::shared_state::health_ports::{RuntimeHealth, WeakRuntimeHealth};
use super::{
    Arc, CHANNEL_ROSTER_MAX_USERS, ChannelId, ChannelMailboxHandle, DiscordBotSettings,
    DispatchRoutingState, EngineRuntime, RestartLifecycle, RuntimeHttpCache, SessionOverrideState,
    UserId, UserRecord, shared_state, turn_completion_events, turn_view_reconciler,
};
#[cfg(any(test, feature = "test-support"))]
use super::{ChannelMailboxRegistry, CoreState, ProviderKind};
use crate::services::turn_orchestrator::{ChannelMailboxSnapshot, MailboxUnreachable};

pub struct SharedData {
    pub engine: Arc<EngineRuntime>,
    pub prior_selector_cwds: shared_state::selector_cwd::PriorSelectorCwds,
    pub settings: tokio::sync::RwLock<DiscordBotSettings>,
    pub api_timestamps: dashmap::DashMap<ChannelId, tokio::time::Instant>,
    pub tmux_relay_coords: Arc<dashmap::DashMap<ChannelId, Arc<RelayState>>>,
    pub restart: RestartLifecycle,
    pub dispatch: DispatchRoutingState,
    pub bot_connected: std::sync::atomic::AtomicBool,
    pub overrides: SessionOverrideState,
    pub last_message_ids: dashmap::DashMap<ChannelId, u64>,
    pub catch_up_retry_pending: dashmap::DashMap<ChannelId, CatchUpRetryState>,
    pub catch_up_scan_in_progress: dashmap::DashMap<ChannelId, (bool, Option<CatchUpRetryState>)>,
    pub tenure_gate: super::gateway_tenure::TenureCell,
    pub channel_rosters: dashmap::DashMap<ChannelId, Vec<UserRecord>>,
    pub http: RuntimeHttpCache,
    pub token_hash: String,
    pub health_registry: WeakRuntimeHealth,
    pub known_slash_commands: tokio::sync::OnceCell<std::collections::HashSet<String>>,
    pub recorded_prompt_ends:
        tokio::sync::broadcast::Sender<crate::services::tui_o::store::agy_delivery::TurnKey>,
    pub turn_completion_events:
        tokio::sync::broadcast::Sender<turn_completion_events::TurnCompletionEvent>,
    pub turn_view_reconciler: turn_view_reconciler::TurnViewReconciler,
    pub router_ports: shared_state::RouterPorts,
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

    #[cfg(unix)]
    pub fn token_hash_for_test(&self) -> &str {
        &self.token_hash
    }
}

impl SharedData {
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

    pub fn signal_recorded_prompt_ended(
        &self,
        key: crate::services::tui_o::store::agy_delivery::TurnKey,
    ) {
        let _ = self.recorded_prompt_ends.send(key);
    }

    pub fn mailbox(&self, channel_id: ChannelId) -> ChannelMailboxHandle {
        self.mailboxes.handle(channel_id)
    }

    pub fn mailbox_peek(&self, channel_id: ChannelId) -> Option<ChannelMailboxHandle> {
        self.mailboxes.peek(channel_id)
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

    #[cfg(unix)]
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

    #[cfg(unix)]
    pub async fn has_active_recorded_mailbox(&self, channel: u64) -> Result<bool, String> {
        Ok(self.active_recorded_mailbox(channel).await?.is_some())
    }

    pub(super) async fn hydrate_pending_queue_from_disk(
        &self,
        channel_id: ChannelId,
        persistence: crate::services::turn_orchestrator::QueuePersistenceContext,
    ) -> Result<
        super::HydratePendingQueueResult,
        crate::services::turn_orchestrator::registry_purge::MailboxRefusal,
    > {
        self.mailboxes
            .with_current_mailbox(channel_id, |handle| async move {
                handle
                    .hydrate_pending_queue_from_disk_or_refused(persistence)
                    .await
            })
            .await
    }

    pub fn health_registry(&self) -> Option<Arc<dyn RuntimeHealth>> {
        self.health_registry.upgrade()
    }

    pub fn delivery_lease(&self, channel_id: ChannelId) -> Arc<DeliveryLeaseCell> {
        self.tmux_relay_coords
            .entry(channel_id)
            .or_default()
            .delivery_lease
            .clone()
    }

    pub fn record_channel_speaker(
        &self,
        channel_id: ChannelId,
        user_id: UserId,
        user_name: &str,
        is_dm: bool,
    ) {
        let record = UserRecord::new(user_id, user_name);
        if is_dm {
            self.channel_rosters.insert(channel_id, vec![record]);
            return;
        }

        match self.channel_rosters.entry(channel_id) {
            dashmap::mapref::entry::Entry::Occupied(mut entry) => {
                let roster = entry.get_mut();
                if let Some(existing) = roster.iter_mut().find(|user| user.id == user_id) {
                    existing.name = record.name;
                } else if roster.len() < CHANNEL_ROSTER_MAX_USERS {
                    roster.push(record);
                }
            }
            dashmap::mapref::entry::Entry::Vacant(entry) => {
                entry.insert(vec![record]);
            }
        }
    }

    pub fn channel_roster(
        &self,
        channel_id: ChannelId,
        fallback_user_id: UserId,
        fallback_user_name: &str,
    ) -> Vec<UserRecord> {
        self.channel_rosters
            .get(&channel_id)
            .map(|entry| entry.clone())
            .filter(|users| !users.is_empty())
            .unwrap_or_else(|| vec![UserRecord::new(fallback_user_id, fallback_user_name)])
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn make_shared_data_for_tests_with_ports(
    pg_pool: Option<sqlx::PgPool>,
    shutdown_remaining: Arc<std::sync::atomic::AtomicUsize>,
    router_ports: shared_state::RouterPorts,
    runtime_ports: shared_state::RuntimePorts,
) -> Arc<SharedData> {
    let tmux_relay_coords = Arc::new(dashmap::DashMap::new());
    let mut prepared_bot_state = None;
    let engine_runtime = EngineRuntime::new(ProviderKind::Claude, 9, pg_pool, Vec::new(), || {
        let core = tokio::sync::Mutex::new(CoreState {
            sessions: std::collections::HashMap::new(),
        });
        let mailboxes = ChannelMailboxRegistry::default();
        let settings = tokio::sync::RwLock::new(DiscordBotSettings::default());
        let api_timestamps = dashmap::DashMap::new();
        prepared_bot_state = Some((settings, api_timestamps));
        (core, mailboxes)
    });
    let (settings, api_timestamps) =
        prepared_bot_state.expect("bootstrap storage initialized once");
    Arc::new(SharedData {
        engine: engine_runtime,
        prior_selector_cwds: Default::default(),
        settings,
        api_timestamps,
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
            current_generation: 0,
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
        dispatch: DispatchRoutingState {
            intake_dedup: dashmap::DashMap::new(),
        },
        bot_connected: std::sync::atomic::AtomicBool::new(false),
        overrides: SessionOverrideState {
            model_overrides: dashmap::DashMap::new(),
            fast_mode_channels: dashmap::DashSet::new(),
            fast_mode_session_reset_pending: dashmap::DashSet::new(),
            model_session_reset_pending: dashmap::DashSet::new(),
            session_reset_pending: dashmap::DashSet::new(),
            model_picker_pending: dashmap::DashMap::new(),
        },
        last_message_ids: dashmap::DashMap::new(),
        catch_up_retry_pending: dashmap::DashMap::new(),
        catch_up_scan_in_progress: dashmap::DashMap::new(),
        tenure_gate: Default::default(),
        channel_rosters: dashmap::DashMap::new(),
        http: RuntimeHttpCache {
            cached_serenity_ctx: tokio::sync::OnceCell::new(),
            cached_bot_token: tokio::sync::OnceCell::new(),
        },
        token_hash: "test-token-hash".to_string(),
        health_registry: WeakRuntimeHealth::default(),
        known_slash_commands: tokio::sync::OnceCell::new(),
        recorded_prompt_ends: tokio::sync::broadcast::channel(256).0,
        turn_completion_events: turn_completion_events::turn_completion_event_bus(),
        turn_view_reconciler: turn_view_reconciler::TurnViewReconciler::default(),
        router_ports,
        runtime_ports,
    })
}

#[cfg(unix)]
impl SharedData {
    pub(in crate::services::discord) async fn native_episode(
        &self,
        key: super::turn_finalizer::TurnKey,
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
