//! Session restore keeps the original policy and side-effect order.
use super::*;
#[cfg(test)]
use crate::services::turn_orchestrator::retry_prompt_codec::RetryPromptContext;

pub(in crate::services::discord) struct Restore<'a> {
    pub session_id: &'a mut Option<String>,
    pub memento_context_loaded: &'a mut bool,
    pub reason: &'a mut &'static str,
    pub force_fresh: bool,
    pub cleared: bool,
    pub session_key: Option<&'a str>,
    pub tmux: Option<&'a str>,
}

pub(in crate::services::discord) async fn restore(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    state: Restore<'_>,
) {
    if state.session_id.is_none() {
        if state.force_fresh {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] ↻ Skipping DB provider session restore for channel {} due to /goal fresh session request",
                channel_id.get()
            );
        } else if state.cleared {
            *state.reason = "session_cleared_by_user";
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] ↻ Skipping DB provider session restore for channel {} due to prior /clear",
                channel_id.get()
            );
        } else if let Some(key) = state.session_key {
            let restored = super::super::super::super::adk_session::fetch_provider_session_id(
                key,
                provider,
                shared.api_port,
            )
            .await;
            if let Some(restored_session_id) = restored {
                *state.reason = "selector_loaded";
                tracing::info!(
                    session_key = key,
                    reason = *state.reason,
                    "loaded provider session selector"
                );
                let mut data = shared.core.lock().await;
                if let Some(session) = data.sessions.get_mut(&channel_id) {
                    session.restore_provider_session(Some(restored_session_id.clone()));
                    *state.memento_context_loaded = session.memento_context_loaded;
                }
                *state.session_id = Some(restored_session_id);
            } else if let Some((recovered, recovered_memento_context_loaded)) =
                restore_live_tui_provider_session_from_binding(
                    shared,
                    channel_id,
                    provider,
                    state.tmux,
                    Some(key),
                )
                .await
            {
                *state.reason = "live_tui_runtime_binding_restored";
                *state.memento_context_loaded = recovered_memento_context_loaded;
                *state.session_id = Some(recovered);
            } else {
                *state.reason = "no_cached_provider_session";
                *state.session_id = None;
            }
        } else {
            *state.reason = "session_key_unavailable";
        }
    }
    // A pane rotation whose settle pass has not run yet still decides the session this turn resumes.
    #[cfg(unix)]
    if let Some(tmux) = state
        .tmux
        .filter(|_| matches!(provider, ProviderKind::Claude))
    {
        let follow = super::super::super::super::tui_prompt_relay::follow_pending_rotation_selector;
        if let Some(new) = follow(shared, channel_id, tmux).await
            && state.session_id.as_deref() != Some(new.as_str())
        {
            *state.session_id = Some(new);
            *state.memento_context_loaded = false;
            *state.reason = "claude_session_rotation_followed";
        }
    }
}

pub(in crate::services::discord) const EXPIRED: &str = "expired_provider_session";

pub(in crate::services::discord) struct ExpiryTarget<'a> {
    pub cwd: &'a str,
    pub key: Option<&'a str>,
    pub logical: Option<&'a str>,
    pub transition: &'a tokio::sync::OwnedMutexGuard<()>,
    pub current: Option<&'a Arc<CancelToken>>,
}

pub(in crate::services::discord) async fn expire_before_resume(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    target: ExpiryTarget<'_>,
    selected: super::super::unverified_thread_resume::Selected<'_>,
) -> Result<bool, &'static str> {
    use adk_engine::services::session_resume::catalog::expiry::Probe;
    let eligible = matches!(provider, ProviderKind::Claude | ProviderKind::Codex);
    if !eligible {
        return Ok(false);
    }
    let Some(logical) = target.logical else {
        return Ok(false);
    };
    let pool = shared.pg_pool.as_ref();
    let id = match selected.session_id.as_ref() {
        Some(id) => id.clone(),
        None => {
            let (Some(pool), Some(key)) = (pool, target.key) else {
                return Ok(false);
            };
            let Ok(Some(ids)) = crate::db::dispatched_sessions::load_provider_session_ids_pg(
                pool,
                key,
                Some(provider.as_str()),
            )
            .await
            else {
                return Ok(false);
            };
            let Some(id) = selector_id(&ids).filter(|_| ids.cwd.as_deref() == Some(target.cwd))
            else {
                return Ok(false);
            };
            id.to_owned()
        }
    };
    let identifier = id.clone();
    let kind = provider.clone();
    let cwd = std::path::PathBuf::from(target.cwd);
    let name = logical.to_owned();
    let captured = tokio::task::spawn_blocking(move || {
        let probe = Probe::for_channel(kind, cwd, identifier, channel.get(), &name)?;
        let expired = probe.expired(std::time::SystemTime::now())?;
        Some((probe, expired))
    })
    .await
    .ok()
    .flatten();
    let Some((probe, expired)) = captured else {
        return Ok(false);
    };
    use crate::services::discord::session_transition::SessionTransitionLease;
    let lease = SessionTransitionLease::borrow(shared.as_ref(), channel, target.transition)
        .map_err(|_| "expired_session_transition_changed")?;
    let turn = ExpiryTurn {
        shared: shared.clone(),
        provider: provider.clone(),
        channel,
        current: target.current.cloned(),
        #[cfg(unix)]
        cwd: target.cwd.to_owned(),
        #[cfg(unix)]
        key: target.key.map(str::to_owned),
        #[cfg(unix)]
        logical: logical.to_owned(),
        id,
        probe,
        expired,
    };
    if !turn.cached_selector_matches().await
        || !turn.quiet().await
        || !crate::services::discord::turn_finalizer::native_prepare::boot_ready(shared, channel)
            .await
    {
        return Err("expired_session_has_unresolved_input_or_new_selector");
    }
    let host =
        crate::services::turn_host::for_observation(pool, provider, channel.get(), target.key)
            .await;
    #[cfg(unix)]
    match &host {
        crate::services::turn_host::TurnHost::Tmux => turn.vacate_tmux().await?,
        crate::services::turn_host::TurnHost::Herdr(plan) => {
            turn.vacate_herdr(plan.row.as_ref(), Some(&plan.endpoint), &lease)
                .await?
        }
        crate::services::turn_host::TurnHost::Return(plan)
            if plan.record.state
                == crate::db::dispatched_sessions::hosted_execution::HostedState::Retired =>
        {
            turn.vacate_herdr(Some(&plan.row), None, &lease).await?
        }
        _ => return Err("expired_session_host_unverified"),
    }
    #[cfg(not(unix))]
    {
        if !matches!(host, crate::services::turn_host::TurnHost::Tmux)
            || !turn.still_expired().await
        {
            return Err("expired_session_host_unverified");
        }
        let _ = lease;
    }
    let mut core = shared.core.lock().await;
    if let Some(session) = core.sessions.get_mut(&channel) {
        if session
            .session_id
            .as_deref()
            .is_some_and(|current| current != turn.id.as_str())
        {
            return Err("expired_session_selector_changed");
        }
        session.clear_provider_session();
    }
    *selected.session_id = None;
    *selected.memento_context_loaded = false;
    *selected.reason = EXPIRED;
    Ok(true)
}

pub(in crate::services::discord) fn permits_cold_dispatch(
    host: &crate::services::turn_host::TurnHost,
    logical: Option<&str>,
) -> bool {
    cold_dispatch(host, logical.map(tmux_presence))
}

fn tmux_presence(logical: &str) -> crate::services::session_host::HostPresence {
    use crate::services::session_host::{HostKind, HostSessionRef, host_for};
    host_for(HostKind::Tmux).presence(HostSessionRef::tmux(logical))
}

pub(super) fn cold_dispatch(
    host: &crate::services::turn_host::TurnHost,
    presence: Option<crate::services::session_host::HostPresence>,
) -> bool {
    use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
    use crate::services::session_host::HostPresence;
    use crate::services::turn_host::TurnHost;

    if presence != Some(HostPresence::Missing) {
        return false;
    }
    match host {
        TurnHost::Herdr(plan) => plan.row.as_ref().is_none_or(|row| match &row.record {
            HostedRecord::Legacy => true,
            HostedRecord::Known(record) => record.state == HostedState::Retired,
            HostedRecord::Unknown(_) => false,
        }),
        TurnHost::Tmux => true,
        TurnHost::Return(plan) => plan.record.state == HostedState::Retired,
        TurnHost::Refused(_) => false,
    }
}

#[derive(Clone)]
struct ExpiryTurn {
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel: ChannelId,
    current: Option<Arc<CancelToken>>,
    #[cfg(unix)]
    cwd: String,
    #[cfg(unix)]
    key: Option<String>,
    #[cfg(unix)]
    logical: String,
    id: String,
    probe: adk_engine::services::session_resume::catalog::expiry::Probe,
    expired: adk_engine::services::session_resume::catalog::expiry::Expired,
}

impl ExpiryTurn {
    async fn cached_selector_matches(&self) -> bool {
        self.shared
            .core
            .lock()
            .await
            .sessions
            .get(&self.channel)
            .is_none_or(|session| session.session_id.as_deref().is_none_or(|id| id == self.id))
    }

    async fn quiet(&self) -> bool {
        if !matches!(
            crate::services::discord::inflight::load_inflight_state_read_only_result(
                &self.provider,
                self.channel.get()
            ),
            Ok(None)
        ) {
            return false;
        }
        let Some(mailbox) = self.shared.mailbox_peek(self.channel) else {
            return self.current.is_none();
        };
        let Ok(snapshot) = mailbox.try_snapshot().await else {
            return false;
        };
        snapshot.pending_user_dispatch.is_none()
            && snapshot.pending_user_dispatch_source_ids.is_empty()
            && match (snapshot.cancel_token.as_ref(), self.current.as_ref()) {
                (None, None) => {
                    snapshot.active_user_message_id.is_none()
                        && snapshot.active_turn_nonce.is_none()
                        && snapshot.active_request_owner.is_none()
                        && snapshot.active_absorbed_source_ids.is_empty()
                }
                (Some(owner), Some(current)) => {
                    Arc::ptr_eq(owner, current)
                        && !crate::services::provider::cancel_requested(Some(current.as_ref()))
                }
                _ => false,
            }
    }

    async fn still_expired(&self) -> bool {
        let (probe, expired) = (self.probe.clone(), self.expired.clone());
        tokio::task::spawn_blocking(move || probe.still_expired(&expired))
            .await
            .unwrap_or(false)
    }

    #[cfg(unix)]
    async fn legacy_selector_key(&self, pool: &sqlx::PgPool, key: &str) -> Option<String> {
        let ids = legacy_selector(pool, &self.shared, &self.provider, self.channel, key).await?;
        (ids.cwd.as_deref() == Some(self.cwd.as_str())
            && selector_id(&ids) == Some(self.id.as_str()))
        .then_some(ids.resolved_session_key)
    }

    #[cfg(unix)]
    async fn vacate_tmux(&self) -> Result<(), &'static str> {
        use crate::services::session_host::{HostLiveness, HostPresence};

        let logical = self.logical.to_owned();
        let presence = tokio::task::spawn_blocking(move || tmux_presence(&logical))
            .await
            .unwrap_or(HostPresence::ProbeFailed);
        if presence == HostPresence::Missing {
            return self
                .still_expired()
                .await
                .then_some(())
                .ok_or("expired_session_source_changed");
        }
        if presence != HostPresence::Present {
            return Err("expired_tmux_identity_unverified");
        }
        let Some(pool) = self.shared.pg_pool.as_ref() else {
            return Err("expired_session_row_unavailable");
        };
        let Some(key) = self.key.as_deref() else {
            return Err("expired_session_key_unavailable");
        };
        let key = self
            .legacy_selector_key(pool, key)
            .await
            .ok_or("expired_tmux_identity_unverified")?;
        let verdict = crate::services::discord::inflight::keyed_teardown(
            Some(pool),
            &self.provider,
            self.channel.get(),
            Some(&key),
            &self.logical,
            Some(HostLiveness::Live),
            EXPIRED,
        )
        .await;
        if !matches!(
            verdict,
            crate::services::discord::inflight::KeyedTeardown::Cleared(_)
        ) || !adk_engine::services::tmux_turn_liveness::idle_cleanup_session_is_unoccupied(
            pool, &key,
        )
        .await
        {
            return Err("expired_tmux_may_be_occupied");
        }
        let closed = if self.provider == ProviderKind::Codex {
            let turn = self.clone();
            let runtime = tokio::runtime::Handle::current();
            tokio::task::spawn_blocking(move || {
                crate::services::codex_tui::input::try_with_composer_mutation_lock(
                    &turn.logical,
                    || runtime.block_on(turn.close_pinned_tmux(&key)),
                )
                .unwrap_or(false)
            })
            .await
            .unwrap_or(false)
        } else {
            self.close_pinned_tmux(&key).await
        };
        if !closed {
            return Err("expired_tmux_not_closed");
        }
        let name = self.logical.to_owned();
        let vacant =
            tokio::task::spawn_blocking(move || tmux_presence(&name) == HostPresence::Missing)
                .await
                .unwrap_or(false);
        vacant.then_some(()).ok_or("expired_tmux_not_vacant")
    }

    #[cfg(unix)]
    async fn close_pinned_tmux(&self, key: &str) -> bool {
        use crate::services::{
            claude::session_handoff::pinned_tmux,
            claude_tui::activity::processes,
            session_host::{HostKind, HostLiveness, HostSessionRef, host_for},
        };
        let Some(pool) = self.shared.pg_pool.as_ref() else {
            return false;
        };
        pinned_tmux::end_for_provider(
            self.provider.as_str(), &self.logical, self.channel.get(), |pin| async move {
                if !self.quiet().await
                    || !self.cached_selector_matches().await
                    || self.legacy_selector_key(pool, key).await.as_deref() != Some(key)
                    || !adk_engine::services::tmux_turn_liveness::idle_cleanup_session_is_unoccupied(pool, key).await
                {
                    return Ok(false);
                }
                let turn = self.clone();
                let idle = tokio::task::spawn_blocking(move || {
                    host_for(HostKind::Tmux).liveness(HostSessionRef::tmux(&turn.logical))
                        == HostLiveness::Live
                        && recorded_idle(
                            &turn.provider, &turn.probe, &turn.expired,
                            (&turn.logical, turn.channel.get(), pin.execution_nonce()),
                            ExpiryForeground::Tmux(&|| processes::observe(&turn.logical)),
                        )
                })
                .await
                .unwrap_or(false);
                Ok(idle && (self.expired.path().is_some()
                    || (self.cached_selector_matches().await
                        && self.legacy_selector_key(pool, key).await.as_deref() == Some(key)
                        && adk_engine::services::tmux_turn_liveness::idle_cleanup_session_is_unoccupied(pool, key).await
                        && self.quiet().await
                        && self.still_expired().await)))
            },
        )
        .await
        .is_ok()
    }

    #[cfg(unix)]
    async fn hosted_selector_matches(
        &self,
        pool: &sqlx::PgPool,
        row: &crate::db::dispatched_sessions::hosted_execution::HostedObservation,
    ) -> bool {
        let Ok(Some(ids)) = row.provider_session_ids(pool).await else {
            return false;
        };
        ids.cwd.as_deref() == Some(self.cwd.as_str()) && selector_id(&ids) == Some(self.id.as_str())
    }

    #[cfg(unix)]
    async fn vacate_herdr(
        &self,
        row: Option<&crate::db::dispatched_sessions::hosted_execution::HostedObservation>,
        endpoint: Option<&crate::services::herdr_launch::HerdrLaunchEndpoint>,
        lease: &crate::services::discord::session_transition::SessionTransitionLease<
            '_,
            SharedData,
        >,
    ) -> Result<(), &'static str> {
        use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
        use crate::services::discord::herdr_terminate::{self, ExecutionEnd, root_replaced};
        use crate::services::herdr_launch::retire;
        let Some(row) = row else {
            return self.vacate_tmux().await;
        };
        let record = match &row.record {
            HostedRecord::Known(record) => record,
            HostedRecord::Legacy => return self.vacate_tmux().await,
            HostedRecord::Unknown(_) => return Err("expired_herdr_row_unverified"),
        };
        let owner = &record.owner;
        let Some(root) = crate::config::runtime_root() else {
            return Err("expired_herdr_root_unavailable");
        };
        if owner.provider != self.provider.as_str()
            || owner.channel_id != self.channel.get().to_string()
            || owner.discord_token_hash != self.shared.token_hash
            || owner.logical_key != self.logical
            || std::path::Path::new(&owner.runtime_root) != root
            || crate::config::session_hosts::local_node().as_deref()
                != Some(owner.owner_node.as_str())
            || endpoint.is_some_and(|at| owner.owner_node != at.execution_node)
        {
            return Err("expired_herdr_owner_changed");
        }
        let Some(pool) = self.shared.pg_pool.as_ref() else {
            return Err("expired_session_row_unavailable");
        };
        if root_replaced::current(pool, row).await.is_err()
            || !self.hosted_selector_matches(pool, row).await
        {
            return Err("expired_herdr_row_changed");
        }
        match record.state {
            HostedState::Retired => {
                if !matches!(
                    crate::services::claude::herdr_turn::input_held(&record.execution_nonce),
                    Ok(false)
                ) {
                    return Err("expired_herdr_retirement_held");
                }
                return self
                    .still_expired()
                    .await
                    .then_some(())
                    .ok_or("expired_session_source_changed");
            }
            HostedState::Pending => return Err("expired_herdr_start_pending"),
            HostedState::Bound => {}
        }
        let (Some(at), Some(endpoint)) = (record.location.as_ref(), endpoint) else {
            return Err("expired_herdr_location_unavailable");
        };
        if at.execution_node != endpoint.execution_node
            || at.endpoint_config_key != endpoint.config_key
            || at.socket_addr != endpoint.socket_addr
            || at.named_session != endpoint.herdr_session
        {
            return Err("expired_herdr_endpoint_changed");
        }
        if !self.still_expired().await || !self.quiet().await {
            return Err("expired_herdr_evidence_changed");
        }
        if let Some(result) =
            herdr_terminate::recover_expiry(&self.shared, row, Some(lease), self.current.is_some())
                .await
        {
            result?;
            return self
                .still_expired()
                .await
                .then_some(())
                .ok_or("expired_session_source_changed");
        }
        let proof = retire::prove(row)
            .await
            .map_err(|_| "expired_herdr_end_unverified")?;
        if proof.ended {
            let target = crate::services::claude::herdr_turn::gate(record)
                .map_err(|_| "expired_herdr_identity_unverified")?;
            if herdr_terminate::execution_end(target, record.clone()).await != ExecutionEnd::Ended {
                return Err("expired_herdr_end_unverified");
            }
            if !self.cached_selector_matches().await
                || !self.hosted_selector_matches(pool, row).await
                || !self.quiet().await
                || !self.still_expired().await
            {
                return Err("expired_herdr_evidence_changed");
            }
            let retired = retire::on_reading(pool, row, record, &proof.reading, proof.ended)
                .await
                .map_err(|_| "expired_herdr_retirement_changed")?;
            if retired.hold != crate::services::claude::herdr_turn::HoldRelease::Released {
                return Err("expired_herdr_retirement_held");
            }
            crate::services::tui_prompt_dedupe::withhold_herdr_execution(
                &self.logical,
                Some(&record.execution_nonce),
            );
            return Ok(());
        }

        self.close_live_herdr(pool, row, record, lease).await
    }

    #[cfg(unix)]
    async fn close_live_herdr(
        &self,
        pool: &sqlx::PgPool,
        row: &crate::db::dispatched_sessions::hosted_execution::HostedObservation,
        record: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
        lease: &crate::services::discord::session_transition::SessionTransitionLease<
            '_,
            SharedData,
        >,
    ) -> Result<(), &'static str> {
        use crate::services::discord::herdr_terminate;

        let holds = async {
            if !self.hosted_selector_matches(pool, row).await
                || !self.cached_selector_matches().await
                || !self.quiet().await
                || !matches!(
                    crate::services::claude::herdr_turn::input_held(&record.execution_nonce),
                    Ok(false)
                )
            {
                return false;
            }
            let Some(key) = row.session_key() else {
                return false;
            };
            if !adk_engine::services::tmux_turn_liveness::idle_cleanup_session_is_unoccupied(
                pool, key,
            )
            .await
            {
                return false;
            }
            StoredExpiry(self.probe.clone(), self.expired.clone())
                .bound_idle(record, self.provider.clone(), self.channel)
                .await
                && self.hosted_selector_matches(pool, row).await
                && self.cached_selector_matches().await
                && (self.expired.path().is_some()
                    || adk_engine::services::tmux_turn_liveness::idle_cleanup_session_is_unoccupied(pool, key).await)
                && self.quiet().await
                && (self.expired.path().is_some() || self.still_expired().await)
        };
        herdr_terminate::close_expired_bound(&self.shared, self.channel, row, lease, holds).await
    }
}

#[cfg(unix)]
use adk_engine::services::session_resume::catalog::expiry::{Expired, Probe};

fn selector_id(ids: &crate::db::dispatched_sessions::ProviderSessionIds) -> Option<&str> {
    let mut known = [
        ids.raw_provider_session_id.as_deref(),
        ids.claude_session_id.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter(|id| !id.is_empty());
    let first = known.next()?;
    known.all(|id| id == first).then_some(first)
}

#[cfg(unix)]
async fn legacy_selector(
    pool: &sqlx::PgPool,
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    key: &str,
) -> Option<crate::db::dispatched_sessions::ProviderSessionIds> {
    use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
    use crate::services::discord::recovery_engine::herdr_server_replaced::canonical_row;
    let row = canonical_row(pool, &shared.token_hash, provider, channel).await?;
    match &row.record {
        HostedRecord::Legacy => {}
        HostedRecord::Known(record) if record.state == HostedState::Retired => {}
        _ => return None,
    }
    let ids = crate::db::dispatched_sessions::load_provider_session_ids_pg(
        pool,
        key,
        Some(provider.as_str()),
    )
    .await
    .ok()??;
    (row.session_key() == Some(ids.resolved_session_key.as_str())).then_some(ids)
}

#[cfg(unix)]
pub(in crate::services::discord) struct StoredExpiry(Probe, Expired);

#[cfg(unix)]
impl StoredExpiry {
    async fn from_ids(
        ids: crate::db::dispatched_sessions::ProviderSessionIds,
        provider: ProviderKind,
        channel: ChannelId,
        logical: String,
    ) -> Option<Self> {
        let native = selector_id(&ids)?.to_owned();
        let cwd = ids.cwd?;
        tokio::task::spawn_blocking(move || {
            let probe = Probe::for_channel(provider, cwd.into(), native, channel.get(), &logical)?;
            let expired = probe.expired(std::time::SystemTime::now())?;
            Some(Self(probe, expired))
        })
        .await
        .ok()?
    }

    pub(in crate::services::discord) async fn bound_idle(
        self,
        record: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
        provider: ProviderKind,
        channel: ChannelId,
    ) -> bool {
        let Ok(target) = crate::services::claude::herdr_turn::gate(record) else {
            return false;
        };
        let (logical, nonce) = (
            record.owner.logical_key.clone(),
            record.execution_nonce.clone(),
        );
        tokio::task::spawn_blocking(move || {
            recorded_idle(
                &provider,
                &self.0,
                &self.1,
                (&logical, channel.get(), &nonce),
                ExpiryForeground::Herdr(&|| target.expiry_foreground_idle()),
            )
        })
        .await
        .unwrap_or(false)
    }
}

#[cfg(unix)]
pub(in crate::services::discord) async fn stored_bound_expiry(
    shared: &SharedData,
    row: &crate::db::dispatched_sessions::hosted_execution::HostedObservation,
) -> Option<StoredExpiry> {
    use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
    use crate::services::discord::herdr_terminate::root_replaced;
    let HostedRecord::Known(record) = &row.record else {
        return None;
    };
    let (provider, channel) = root_replaced::local(shared, record).ok()?;
    let pool = shared
        .pg_pool
        .as_ref()
        .filter(|_| record.state == HostedState::Bound)?;
    let ids = row.provider_session_ids(pool).await.ok()??;
    StoredExpiry::from_ids(ids, provider, channel, record.owner.logical_key.clone()).await
}

#[cfg(unix)]
pub(in crate::services::discord) async fn stored_legacy_idle_expiry(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    key: &str,
    logical: &str,
) -> bool {
    use crate::services::claude_tui::activity::processes;
    use crate::services::session_host::{
        HostKind, HostLiveness, HostPresence, HostSessionRef, host_for,
    };
    use crate::services::tui_prompt_dedupe::binding_context::{
        SpawnNonceMarker, observe_spawn_nonce_marker,
    };
    let Some(pool) = shared.pg_pool.as_ref() else {
        return false;
    };
    let Some(ids) = legacy_selector(pool, shared, provider, channel, key).await else {
        return false;
    };
    let (provider, logical) = (provider.clone(), logical.to_owned());
    let Some(StoredExpiry(probe, expired)) =
        StoredExpiry::from_ids(ids, provider.clone(), channel, logical.clone()).await
    else {
        return false;
    };
    tokio::task::spawn_blocking(move || match tmux_presence(&logical) {
        HostPresence::Missing => probe.still_expired(&expired),
        HostPresence::Present => {
            let SpawnNonceMarker::Known(nonce) = observe_spawn_nonce_marker(&logical) else {
                return false;
            };
            host_for(HostKind::Tmux).liveness(HostSessionRef::tmux(&logical)) == HostLiveness::Live
                && recorded_idle(
                    &provider,
                    &probe,
                    &expired,
                    (&logical, channel.get(), &nonce),
                    ExpiryForeground::Tmux(&|| processes::observe(&logical)),
                )
        }
        _ => false,
    })
    .await
    .unwrap_or(false)
}

#[cfg(unix)]
fn durable_source(
    provider: &ProviderKind,
    logical: &str,
    channel: u64,
    nonce: &str,
) -> Option<(
    crate::services::tui_prompt_dedupe::binding_context::BindingContext,
    crate::services::tui_prompt_dedupe::binding_events::SourceId,
)> {
    use crate::services::tui_prompt_dedupe::{binding_context, binding_events};
    let context = binding_context::execution_context(provider.as_str(), nonce).ok()?;
    let root = crate::config::runtime_root()?;
    if context.tmux_session != logical
        || context.channel_id != Some(channel)
        || std::path::Path::new(&context.owner_runtime_root) != root
        || context
            .host
            .as_ref()
            .is_some_and(|stored| binding_context::stable_host_identity().as_ref() != Some(stored))
    {
        return None;
    }
    let pin = match provider {
        ProviderKind::Claude => {
            let (pin, history) =
                binding_events::claude_history(channel, logical, Some(nonce)).ok()?;
            let pin = pin?;
            if !history.complete
                || history.awaiting.is_some()
                || history.current.as_ref().and_then(|v| v.pin.as_ref()) != Some(&pin)
            {
                return None;
            }
            pin
        }
        ProviderKind::Codex if context.source_policy.as_deref() == Some("verified") => {
            let fold = binding_events::codex::read_ownership(&context).ok()?;
            if fold.conflicted || !fold.pending.is_empty() {
                return None;
            }
            fold.verified?.source
        }
        ProviderKind::Codex
            if matches!(
                context.source_policy.as_deref(),
                None | Some("legacy" | "shadow")
            ) =>
        {
            let event = binding_events::records_strict(channel)
                .ok()?
                .ok()?
                .into_iter()
                .rfind(|event| {
                    event.channel_id == channel
                        && event.provider == "codex"
                        && event.tmux_session == logical
                })?;
            if event.execution_nonce.as_deref() != Some(nonce) {
                return None;
            }
            match event.new {
                binding_events::BindingTarget::Source(source)
                | binding_events::BindingTarget::Resolved { source, .. } => source,
                _ => return None,
            }
        }
        _ => return None,
    };
    Some((context, pin))
}

#[cfg(unix)]
enum ExpiryForeground<'a> {
    Tmux(&'a dyn Fn() -> crate::services::claude_tui::activity::processes::Descendants),
    Herdr(&'a dyn Fn() -> Option<bool>),
}

#[cfg(unix)]
fn recorded_idle(
    provider: &ProviderKind,
    probe: &Probe,
    evidence: &Expired,
    (logical, channel, nonce): (&str, u64, &str),
    foreground: ExpiryForeground<'_>,
) -> bool {
    use crate::services::claude_tui::activity::processes::Descendants;
    use crate::services::codex_tui::readiness::{self, Pane, Verdict};
    use crate::services::platform::tmux::PaneLiveness;
    let Some((context, pin)) = durable_source(provider, logical, channel, nonce) else {
        return false;
    };
    if !probe.names_source(&pin, evidence) {
        return false;
    }
    if let ExpiryForeground::Herdr(observe) = &foreground
        && observe() != Some(true)
    {
        return false;
    }
    let idle = match (evidence.path(), provider, foreground) {
        (None, _, ExpiryForeground::Tmux(observe)) => observe() == Descendants::NoneObserved,
        (None, _, ExpiryForeground::Herdr(_)) => true,
        (_, ProviderKind::Claude, _) => {
            crate::services::claude_tui::activity::recorded_idle(&context, &pin)
        }
        (_, ProviderKind::Codex, foreground) => matches!(
            readiness::decide(
                Pane {
                    liveness: PaneLiveness::Live,
                    nonce: Some(nonce.to_owned()),
                    floor: Some(context.created_at),
                    source: pin.path.clone(),
                    children: &|| match &foreground {
                        ExpiryForeground::Tmux(observe) => observe(),
                        ExpiryForeground::Herdr(_) => Descendants::Unknown,
                    },
                },
                chrono::Utc::now(),
            ),
            Verdict::Idle(_)
        ),
        _ => false,
    };
    idle && durable_source(provider, logical, channel, nonce).as_ref() == Some(&(context, pin))
        && probe.still_expired(evidence)
}

#[cfg(test)]
#[path = "session_preparation/expiry_tests.rs"]
mod expiry_tests;

#[cfg(test)]
pub(in crate::services::discord) async fn selected_reply(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    context: RetryPromptContext,
) -> (RetryPromptContext, Option<String>) {
    let prepared = super::retry_prompt::prepare(shared, provider, channel, context).await;
    (prepared.context, prepared.rendered)
}
