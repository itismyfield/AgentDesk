//! The registry's side of the KE health ports: each call runs the health function KE called
//! before, with the same arguments.

use std::sync::Arc;

use futures::future::BoxFuture;
use poise::serenity_prelude::{ChannelId, Http};
use sqlx::PgPool;

use super::{HeadlessAgentTurnReservation, HealthRegistry, ProviderEntry};
use crate::domain::bot_role::UtilityBotRole;
use crate::services::discord::SharedData;
use crate::services::discord::commands::stop;
use crate::services::discord::health::health_port::{
    AxisBSite, FinishCancelledMailboxResult, HeadlessDmTurnStart, HeadlessTurnPort,
    HeadlessTurnReservationView, HeadlessTurnStart, QueueCancelPort, ResumePorts,
    ResumeRuntimePort, RoutineProcessPort, StaleSweepPort,
};
#[cfg(unix)]
use crate::services::discord::herdr_terminate::{
    IdleRuntime, OperatorTerminate, RetiredExclusion, TerminationResult, UnownedIdleRuntime,
    http_force::{Expected, Released, terminate_for_http},
    terminate_idle_herdr,
};
use crate::services::discord::host_defer_gate;
use crate::services::discord::router::SessionTransitionCompletion;
use crate::services::discord::shared_state::health_ports::{
    ChannelRuntimeLookup, RuntimeHealth, UnboundRuntimeSnapshot,
};
use crate::services::provider::ProviderKind;
use crate::services::session_host::herdr_host::{HostedIdleGuard, HostedIdlePort};
use crate::services::session_host::transition_lock::SessionTransitionGuard;
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, HeadlessTurnStartError, HeadlessTurnStartOutcome,
};

pub(super) async fn provider_runtimes_named(
    entries: &tokio::sync::Mutex<Vec<ProviderEntry>>,
    provider: &ProviderKind,
) -> Vec<Arc<SharedData>> {
    entries
        .lock()
        .await
        .iter()
        .filter(|entry| entry.name.eq_ignore_ascii_case(provider.as_str()))
        .map(|entry| entry.shared.clone())
        .collect()
}

#[cfg(unix)]
struct UnownedIdle {
    entries: Arc<tokio::sync::Mutex<Vec<ProviderEntry>>>,
    runtimes: Vec<Arc<SharedData>>,
    provider: ProviderKind,
    channel: ChannelId,
}

#[cfg(unix)]
impl UnownedIdle {
    async fn resolve(
        registry: &HealthRegistry,
        provider: ProviderKind,
        channel: ChannelId,
    ) -> Result<IdleRuntime<Self>, String> {
        let runtimes = registry.all_shared_for_provider(&provider).await;
        let owner =
            super::runtime_resolve::find_waiting_channel_shared(registry, channel, &provider)
                .await?;
        let scope = Self {
            entries: registry.providers.clone(),
            runtimes,
            provider,
            channel,
        };
        if !scope.same_runtimes().await {
            return Err("provider runtimes changed".into());
        }
        Ok(match owner {
            Some(shared) => IdleRuntime::Owned(shared),
            None => IdleRuntime::Unowned(scope),
        })
    }

    async fn same_runtimes(&self) -> bool {
        let current = provider_runtimes_named(&self.entries, &self.provider).await;
        self.runtimes.len() == current.len()
            && self
                .runtimes
                .iter()
                .zip(&current)
                .all(|(old, now)| Arc::ptr_eq(old, now))
    }
}

#[cfg(unix)]
impl UnownedIdleRuntime for UnownedIdle {
    fn transitions(&self) -> Result<Vec<SessionTransitionGuard>, &'static str> {
        self.runtimes
            .iter()
            .map(|shared| {
                shared
                    .session_transition_locks
                    .lock(self.channel)
                    .try_lock_owned()
            })
            .collect::<Result<_, _>>()
            .map_err(|_| "transition busy")
    }

    async fn unoccupied(&self) -> bool {
        for shared in &self.runtimes {
            let settings = shared.settings.read().await.clone();
            let explicit = settings.allowed_channel_ids.contains(&self.channel.get());
            let context = shared.http.cached_serenity_ctx.get();
            if explicit
                || (self.runtimes.len() == 1
                    && (context.is_some() || settings.allowed_channel_ids.is_empty()))
                || match context {
                    Some(ctx) => {
                        crate::services::discord::provider_handles_channel(
                            ctx,
                            &self.provider,
                            &settings,
                            self.channel,
                        )
                        .await
                    }
                    None => false,
                }
            {
                return false;
            }
        }
        self.same_runtimes().await
            && self.runtimes.iter().all(|shared| {
                shared.mailbox_peek(self.channel).is_none()
                    && !shared.turn_start_times.contains_key(&self.channel)
            })
            && matches!(
                crate::services::discord::inflight::load_inflight_state_read_only_result(
                    &self.provider,
                    self.channel.get(),
                ),
                Ok(None)
            )
    }
}

impl HostedIdlePort for HealthRegistry {
    fn terminate_idle(
        &self,
        pool: PgPool,
        key: String,
        guard: HostedIdleGuard,
    ) -> BoxFuture<'_, Result<(), &'static str>> {
        Box::pin(async move {
            #[cfg(unix)]
            {
                match terminate_idle_herdr(pool, key, guard, |provider, channel| {
                    UnownedIdle::resolve(self, provider, channel)
                })
                .await
                {
                    TerminationResult::Retired => Ok(()),
                    TerminationResult::Disabled => Err("idle_terminate_disabled"),
                    TerminationResult::Refused(_) => Err("idle_terminate_refused"),
                    other => Err(other.outcome().0),
                }
            }
            #[cfg(not(unix))]
            {
                drop((pool, key, guard));
                Err("host_idle_cleanup_unsupported")
            }
        })
    }
}

impl QueueCancelPort for HealthRegistry {
    fn schedule_pending_queue_drain_after_cancel<'a>(
        &'a self,
        provider_name: &'a str,
        channel_id: ChannelId,
        reason: &'static str,
    ) -> BoxFuture<'a, Option<usize>> {
        Box::pin(async move {
            let outcome = super::schedule_pending_queue_drain_after_cancel(
                self,
                provider_name,
                channel_id,
                reason,
            )
            .await;
            outcome.queue_depth_after
        })
    }

    fn finish_cancelled_provider_channel_mailbox<'a>(
        registry: Option<&'a Self>,
        provider_name: Option<&'a str>,
        channel_id: Option<u64>,
        stop_source: &'static str,
        expected_actor: Option<&'a ChannelMailboxHandle>,
    ) -> BoxFuture<'a, FinishCancelledMailboxResult> {
        Box::pin(super::finish_cancelled_provider_channel_mailbox(
            registry,
            provider_name,
            channel_id,
            stop_source,
            expected_actor,
        ))
    }

    fn channel_token_hash<'a>(
        &'a self,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
    ) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            let shared = self
                .shared_for_provider_on_channel(provider, channel_id)
                .await?;
            Some(shared.token_hash.clone())
        })
    }

    fn run_herdr_cancel<'a>(
        &'a self,
        provider: &'a ProviderKind,
        channel: u64,
    ) -> BoxFuture<'a, Option<serde_json::Value>> {
        Box::pin(stop::run_herdr_cancel(self, provider, channel))
    }
}

impl StaleSweepPort<AxisBSite> for HealthRegistry {
    fn automatic_stale_sweep_warrants<'a>(
        &'a self,
        session_key: &'a str,
        provider_name: &'a str,
        site: AxisBSite,
    ) -> BoxFuture<'a, bool> {
        Box::pin(super::stale_sweep::automatic_stale_sweep_warrants(
            self,
            session_key,
            provider_name,
            site,
        ))
    }
}

impl HeadlessTurnReservationView for HeadlessAgentTurnReservation {
    fn turn_id(&self) -> &str {
        HeadlessAgentTurnReservation::turn_id(self)
    }
}

impl HeadlessTurnPort for HealthRegistry {
    type Reservation = HeadlessAgentTurnReservation;

    fn reserve_headless_agent_turn(&self, channel_id: ChannelId) -> HeadlessAgentTurnReservation {
        super::reserve_headless_agent_turn(channel_id)
    }

    fn start_reserved_headless_agent_turn_with_owner_channel<'a>(
        &'a self,
        start: HeadlessTurnStart,
        reservation: HeadlessAgentTurnReservation,
    ) -> BoxFuture<'a, Result<HeadlessTurnStartOutcome, HeadlessTurnStartError>> {
        let HeadlessTurnStart {
            owner_channel_id,
            turn_channel_id,
            owner_provider,
            prompt,
            source,
            metadata,
            channel_name_hint,
            tmux_session_label,
        } = start;
        Box::pin(
            super::start_reserved_headless_agent_turn_with_owner_channel(
                self,
                owner_channel_id,
                turn_channel_id,
                owner_provider,
                prompt,
                source,
                metadata,
                channel_name_hint,
                tmux_session_label,
                reservation,
            ),
        )
    }

    fn reserve_headless_agent_turn_in_dm<'a>(
        &'a self,
        owner_channel_id: ChannelId,
        dm_user_id: u64,
        owner_provider: &'a ProviderKind,
    ) -> BoxFuture<'a, Result<(ChannelId, HeadlessAgentTurnReservation), HeadlessTurnStartError>>
    {
        Box::pin(super::reserve_headless_agent_turn_in_dm(
            self,
            owner_channel_id,
            dm_user_id,
            owner_provider,
        ))
    }

    fn start_reserved_headless_agent_turn_in_dm<'a>(
        &'a self,
        start: HeadlessDmTurnStart,
        reservation: HeadlessAgentTurnReservation,
    ) -> BoxFuture<'a, Result<HeadlessTurnStartOutcome, HeadlessTurnStartError>> {
        let HeadlessDmTurnStart {
            owner_channel_id,
            dm_channel_id,
            dm_user_id,
            owner_provider,
            prompt,
            source,
            metadata,
            tmux_session_label,
        } = start;
        Box::pin(super::start_reserved_headless_agent_turn_in_dm(
            self,
            owner_channel_id,
            dm_channel_id,
            dm_user_id,
            owner_provider,
            prompt,
            source,
            metadata,
            tmux_session_label,
            reservation,
        ))
    }
}

impl RoutineProcessPort for HealthRegistry {
    fn cancel_routine_process_turn<'a>(
        &'a self,
        provider: &'a ProviderKind,
        channel: ChannelId,
        turn_id: &'a str,
        reason: &'a str,
    ) -> BoxFuture<'a, bool> {
        Box::pin(super::cancel_routine_process_turn(
            self, provider, channel, turn_id, reason,
        ))
    }
}

impl ResumeRuntimePort for HealthRegistry {
    type Runtime = SharedData;
    type TransitionGuard = SessionTransitionGuard;

    fn resume_runtime_for_channel<'a>(
        &'a self,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
    ) -> BoxFuture<'a, Option<Arc<SharedData>>> {
        Box::pin(super::resume_runtime_for_channel(
            self, provider, channel_id,
        ))
    }

    fn channel_has_active_turn<'a>(
        &'a self,
        provider_name: &'a str,
        channel_id: ChannelId,
    ) -> BoxFuture<'a, bool> {
        Box::pin(super::channel_has_active_turn(
            self,
            provider_name,
            channel_id,
        ))
    }

    fn session_transition_completion(
        shared: &Arc<SharedData>,
        channel_id: ChannelId,
    ) -> impl Send + '_ {
        SessionTransitionCompletion::new(shared, channel_id)
    }

    fn acquire_session_transition(
        shared: &SharedData,
        channel_id: ChannelId,
    ) -> BoxFuture<'_, Option<Self::TransitionGuard>> {
        Box::pin(async move {
            shared
                .session_transition_locks
                .acquire(channel_id)
                .await
                .ok()
        })
    }

    #[cfg(unix)]
    fn resume_hosted(
        shared: &Arc<SharedData>,
        request: super::health_port::HostedResumeRequest,
        transition: Self::TransitionGuard,
    ) -> super::health_port::HostedResumeFuture<'_> {
        Box::pin(crate::services::discord::commands::resume_herdr(
            shared.clone(),
            request,
            transition,
        ))
    }

    fn retain_resume_runtime_owner_before_teardown(
        shared: &SharedData,
        channel_id: ChannelId,
        tmux_session_name: &str,
    ) -> bool {
        super::retain_resume_runtime_owner_before_teardown(shared, channel_id, tmux_session_name)
    }

    fn clear_resume_runtime_owner_after_death(shared: &SharedData, tmux_session_name: &str) {
        super::clear_resume_runtime_owner_after_death(shared, tmux_session_name)
    }

    fn rebind_channel_provider_session<'a>(
        shared: &'a SharedData,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
        cwd: &'a str,
        session_id: &'a str,
        tmux_session_name: &'a str,
        retain_runtime_owner: bool,
    ) -> BoxFuture<'a, ()> {
        Box::pin(super::rebind_channel_provider_session(
            shared,
            provider,
            channel_id,
            cwd,
            session_id,
            tmux_session_name,
            retain_runtime_owner,
        ))
    }
}

pub(crate) fn resume_ports(registry: Option<&HealthRegistry>) -> ResumePorts<'_, HealthRegistry> {
    ResumePorts {
        registry,
        host_refusal: |pool, provider, channel, key, tmux| {
            Box::pin(host_defer_gate::resume_host_refusal(
                pool, provider, channel, key, tmux,
            ))
        },
    }
}

pub(in crate::services::discord) fn registry_for(
    shared: &SharedData,
) -> Option<Arc<HealthRegistry>> {
    let registry: Arc<dyn std::any::Any + Send + Sync> = shared.health_registry()?;
    Arc::downcast(registry).ok()
}

impl ChannelRuntimeLookup for HealthRegistry {
    fn shared_for_provider_on_channel<'a>(
        &'a self,
        provider: &'a ProviderKind,
        channel: ChannelId,
    ) -> BoxFuture<'a, Option<Arc<SharedData>>> {
        Box::pin(HealthRegistry::shared_for_provider_on_channel(
            self, provider, channel,
        ))
    }
}

impl RuntimeHealth for HealthRegistry {
    fn registered_token_hashes<'a>(
        &'a self,
        provider: &'a ProviderKind,
    ) -> BoxFuture<'a, Vec<String>> {
        Box::pin(HealthRegistry::registered_token_hashes(self, provider))
    }

    fn all_shared_for_provider<'a>(
        &'a self,
        provider: &'a ProviderKind,
    ) -> BoxFuture<'a, Vec<Arc<SharedData>>> {
        Box::pin(HealthRegistry::all_shared_for_provider(self, provider))
    }

    fn provider_bot_http<'a>(&'a self, bot: &'a str) -> BoxFuture<'a, Option<Arc<Http>>> {
        Box::pin(HealthRegistry::provider_bot_http(self, bot))
    }

    fn dm_default_agent_authorizes_private_channel<'a>(
        &'a self,
        channel_id: ChannelId,
        is_private_channel: bool,
        source: &'a str,
    ) -> BoxFuture<'a, bool> {
        Box::pin(HealthRegistry::dm_default_agent_authorizes_private_channel(
            self,
            channel_id,
            is_private_channel,
            source,
        ))
    }

    fn utility_bot_http_clone(&self, role: UtilityBotRole) -> BoxFuture<'_, Option<Arc<Http>>> {
        Box::pin(HealthRegistry::utility_bot_http_clone(self, role))
    }

    fn utility_bot_user_id(&self, role: UtilityBotRole) -> BoxFuture<'_, Option<u64>> {
        Box::pin(HealthRegistry::utility_bot_user_id(self, role))
    }

    fn unbound_runtime_snapshot(&self) -> BoxFuture<'_, UnboundRuntimeSnapshot> {
        Box::pin(HealthRegistry::unbound_runtime_snapshot(self))
    }

    fn with_unbound_membership(
        &self,
        expected_generation: u64,
        publish: &mut dyn FnMut(),
    ) -> Result<(), &'static str> {
        HealthRegistry::with_unbound_membership(self, expected_generation, publish)
    }
}

#[cfg(unix)]
impl crate::services::turn_orchestrator::HttpTerminate for HealthRegistry {
    fn terminate_for_http<T, P>(
        &self,
        pool: PgPool,
        (session_key, execution_nonce, expected): (String, String, Expected),
        reason: &str,
        postlude: P,
    ) -> impl Future<Output = ((&'static str, String), Option<T>)> + Send
    where
        T: Released,
        P: for<'a> FnOnce(&'a RetiredExclusion) -> BoxFuture<'a, T> + Send + 'static,
    {
        let request = OperatorTerminate {
            session_key,
            execution_nonce,
        };
        async move {
            let bound = (request, expected);
            let (result, applied) = terminate_for_http(self, pool, bound, reason, postlude).await;
            (result.outcome(), applied)
        }
    }
}
