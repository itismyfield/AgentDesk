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
    let Some(id) = selected.session_id.as_ref().cloned() else {
        return Ok(false);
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
        shared,
        provider,
        channel,
        target: &target,
        id: &id,
        probe: &probe,
        expired: &expired,
        #[cfg(unix)]
        logical,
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
            .is_some_and(|current| current != id.as_str())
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

struct ExpiryTurn<'a> {
    shared: &'a Arc<SharedData>,
    provider: &'a ProviderKind,
    channel: ChannelId,
    target: &'a ExpiryTarget<'a>,
    #[cfg(unix)]
    logical: &'a str,
    id: &'a str,
    probe: &'a adk_engine::services::session_resume::catalog::expiry::Probe,
    expired: &'a adk_engine::services::session_resume::catalog::expiry::Expired,
}

impl ExpiryTurn<'_> {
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
                self.provider,
                self.channel.get()
            ),
            Ok(None)
        ) {
            return false;
        }
        let Some(mailbox) = self.shared.mailbox_peek(self.channel) else {
            return self.target.current.is_none();
        };
        let Ok(snapshot) = mailbox.try_snapshot().await else {
            return false;
        };
        snapshot.pending_user_dispatch.is_none()
            && snapshot.pending_user_dispatch_source_ids.is_empty()
            && match (snapshot.cancel_token.as_ref(), self.target.current) {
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
    fn bound_source_matches(&self) -> bool {
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(self.logical)
            .is_some_and(|binding| {
                use crate::services::agent_protocol::RuntimeHandoffKind;
                matches!(
                    (self.provider, binding.runtime_kind),
                    (ProviderKind::Claude, RuntimeHandoffKind::ClaudeTui)
                        | (ProviderKind::Codex, RuntimeHandoffKind::CodexTui)
                ) && binding.session_id.as_deref() == Some(self.id)
                    && self.probe.names(&binding.output_path, self.expired)
            })
    }

    #[cfg(unix)]
    async fn vacate_tmux(&self) -> Result<(), &'static str> {
        use crate::services::session_host::{
            HostKind, HostLiveness, HostPresence, HostSessionRef, host_for,
        };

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
        if presence != HostPresence::Present
            || !self.bound_source_matches()
            || crate::services::tui_prompt_dedupe::owner_channel_for_tmux_session(self.logical)
                != Some(self.channel.get())
        {
            return Err("expired_tmux_identity_unverified");
        }
        let Some(pool) = self.shared.pg_pool.as_ref() else {
            return Err("expired_session_row_unavailable");
        };
        let Some(key) = self.target.key else {
            return Err("expired_session_key_unavailable");
        };
        let verdict = crate::services::discord::inflight::keyed_teardown(
            Some(pool),
            self.provider,
            self.channel.get(),
            Some(key),
            self.logical,
            Some(HostLiveness::Live),
            EXPIRED,
        )
        .await;
        if !matches!(
            verdict,
            crate::services::discord::inflight::KeyedTeardown::Cleared(_)
        ) || !crate::services::tmux_turn_liveness::idle_cleanup_session_is_unoccupied(pool, key)
            .await
        {
            return Err("expired_tmux_may_be_occupied");
        }
        if *self.provider == ProviderKind::Codex {
            let (probe, expired, logical, channel) = (
                self.probe.clone(),
                self.expired.clone(),
                self.logical.to_string(),
                self.channel.get(),
            );
            let id = self.id.to_owned();
            let closed = tokio::task::spawn_blocking(move || {
                close_idle_codex_tmux(&probe, &expired, &logical, channel, &id)
            })
            .await
            .unwrap_or(false);
            if !closed {
                return Err("expired_codex_tmux_not_closed");
            }
        } else {
            use crate::services::claude::session_handoff::pinned_tmux;
            pinned_tmux::end(self.logical, self.channel.get(), None, |_| async {
                if !self.quiet().await
                    || !self.cached_selector_matches().await
                    || !self.still_expired().await
                {
                    return Ok(false);
                }
                let logical = self.logical.to_owned();
                Ok(tokio::task::spawn_blocking(move || {
                    host_for(HostKind::Tmux).liveness(HostSessionRef::tmux(&logical))
                        == HostLiveness::Live
                        && claude_idle_for_expiry(&logical)
                        && crate::services::claude_tui::host_input::observe_draft(&logical)
                            .is_some_and(|capture| composer_empty(&ProviderKind::Claude, &capture))
                })
                .await
                .unwrap_or(false)
                    && self.bound_source_matches()
                    && crate::services::tmux_turn_liveness::idle_cleanup_session_is_unoccupied(
                        pool, key,
                    )
                    .await)
            })
            .await
            .map_err(|_| "expired_claude_tmux_not_closed")?;
        }
        let name = self.logical.to_owned();
        let vacant =
            tokio::task::spawn_blocking(move || tmux_presence(&name) == HostPresence::Missing)
                .await
                .unwrap_or(false);
        vacant.then_some(()).ok_or("expired_tmux_not_vacant")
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
        let values = [
            ids.raw_provider_session_id.as_deref(),
            ids.claude_session_id.as_deref(),
        ];
        let mut known = values
            .into_iter()
            .flatten()
            .filter(|id| !id.is_empty())
            .peekable();
        ids.cwd.as_deref() == Some(self.target.cwd)
            && known.peek().is_some()
            && known.all(|id| id == self.id)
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
        use crate::services::termination_audit::host_terminate::CloseAuthority;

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
        if let Some(candidate) = root_replaced::candidate_for(row) {
            if self.target.current.is_some() {
                crate::services::discord::recovery_engine::herdr_server_replaced::demand(
                    self.shared,
                    self.channel.get(),
                );
                return Err("expired_herdr_recovery_held");
            }
            return match root_replaced::recover(self.shared, pool, &candidate, Some(lease)).await {
                root_replaced::Recovery::Retired => Ok(()),
                _ => Err("expired_herdr_recovery_held"),
            };
        }
        let proof = retire::prove(row)
            .await
            .map_err(|_| "expired_herdr_end_unverified")?;
        if proof.ended {
            let target = crate::services::claude::herdr_turn::gate(record)
                .map_err(|_| "expired_herdr_identity_unverified")?;
            if herdr_terminate::execution_end(target, record.clone()).await != ExecutionEnd::Ended
            {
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
                self.logical,
                Some(&record.execution_nonce),
            );
            return Ok(());
        }

        close_live_herdr_if_enabled(
            CloseAuthority::Operator.enabled(),
            self.close_live_herdr(pool, row, record),
        )
        .await
    }

    #[cfg(unix)]
    async fn close_live_herdr(
        &self,
        pool: &sqlx::PgPool,
        row: &crate::db::dispatched_sessions::hosted_execution::HostedObservation,
        record: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
    ) -> Result<(), &'static str> {
        use crate::services::discord::herdr_terminate::{self, root_replaced};
        use crate::services::termination_audit::host_terminate::CloseAuthority;

        let held = crate::services::claude::herdr_turn::input_held(&record.execution_nonce);
        if !self.bound_source_matches() || !matches!(held, Ok(false)) {
            return Err("expired_herdr_source_or_hold_unverified");
        }
        let target = crate::services::claude::herdr_turn::gate(record)
            .map_err(|_| "expired_herdr_identity_unverified")?;
        let holds = async {
            if root_replaced::current(pool, row).await.is_err()
                || !self.hosted_selector_matches(pool, row).await
                || !self.cached_selector_matches().await
                || !self.quiet().await
                || !self.still_expired().await
                || !matches!(
                    crate::services::claude::herdr_turn::input_held(&record.execution_nonce),
                    Ok(false)
                )
                || !self.bound_source_matches()
            {
                return false;
            }
            let Some(key) = row.session_key() else {
                return false;
            };
            if !crate::services::tmux_turn_liveness::idle_cleanup_session_is_unoccupied(pool, key)
                .await
            {
                return false;
            }
            let idle = crate::services::discord::turn_presence::activity::activity_now(
                self.shared,
                self.provider,
                self.channel,
            )
            .await
            .activity
                == crate::services::discord::turn_presence::activity::Activity::Idle;
            if !idle {
                return false;
            }
            let (kind, logical) = (self.provider.clone(), self.logical.to_owned());
            tokio::task::spawn_blocking(move || {
                (kind != ProviderKind::Claude || claude_idle_for_expiry(&logical))
                    && target
                        .capture_ansi(-80)
                        .is_some_and(|capture| composer_empty(&kind, &capture))
            })
            .await
            .unwrap_or(false)
                && self.bound_source_matches()
                && self.still_expired().await
        };
        let fence = herdr_terminate::close_execution(record, holds, CloseAuthority::Operator)
            .await
            .map_err(|_| "expired_herdr_not_closed")?;
        let retirement = herdr_terminate::retire_confirmed(pool, row, record).await;
        drop(fence);
        retirement.map_err(|_| "expired_herdr_retirement_changed")
    }
}

#[cfg(unix)]
pub(super) async fn close_live_herdr_if_enabled(
    terminate_enabled: bool,
    close_and_retire: impl std::future::Future<Output = Result<(), &'static str>>,
) -> Result<(), &'static str> {
    if !terminate_enabled {
        return Err("expired_herdr_termination_disabled");
    }
    close_and_retire.await
}

#[cfg(unix)]
fn close_idle_codex_tmux(
    probe: &adk_engine::services::session_resume::catalog::expiry::Probe,
    evidence: &adk_engine::services::session_resume::catalog::expiry::Expired,
    logical: &str,
    channel: u64,
    id: &str,
) -> bool {
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::claude_tui::{activity::processes, host_input::observe_draft};
    use crate::services::codex_tui::readiness::{self, Pane, Verdict};
    use crate::services::platform::tmux::PaneLiveness;
    use crate::services::session_host::{
        HostKind, HostLiveness, HostSessionRef, IdleCleanupRequest, host_for,
    };
    use crate::services::tui_prompt_dedupe as bindings;
    use bindings::binding_context::{
        SpawnNonceMarker, execution_context, observe_spawn_nonce_marker,
    };

    let host = host_for(HostKind::Tmux);
    let request = IdleCleanupRequest {
        session_name: logical,
        reason: EXPIRED,
        prove_idle: Box::new(|authority| {
            let refused = || ("expired_codex_execution_unverified", None);
            let binding =
                bindings::runtime_binding_for_tmux_session_under_source_authority(authority)
                    .filter(|binding| {
                        binding.runtime_kind == RuntimeHandoffKind::CodexTui
                            && binding.session_id.as_deref() == Some(id)
                            && probe.names(&binding.output_path, evidence)
                    })
                    .ok_or_else(refused)?;
            let SpawnNonceMarker::Known(nonce) = observe_spawn_nonce_marker(logical) else {
                return Err(refused());
            };
            let context = execution_context("codex", &nonce).map_err(|_| refused())?;
            if context.tmux_session != logical
                || context.channel_id != Some(channel)
                || bindings::owner_channel_for_tmux_session(logical) != Some(channel)
                || host.liveness(HostSessionRef::tmux(logical)) != HostLiveness::Live
            {
                return Err(refused());
            }
            let pane = Pane {
                liveness: PaneLiveness::Live,
                nonce: Some(nonce.clone()),
                floor: Some(context.created_at),
                source: binding.output_path.into(),
                children: &|| processes::observe(logical),
            };
            if !matches!(
                readiness::decide(pane, chrono::Utc::now()),
                Verdict::Idle(_)
            ) || !observe_draft(logical)
                .is_some_and(|capture| composer_empty(&ProviderKind::Codex, &capture))
                || !probe.still_expired(evidence)
                || !matches!(observe_spawn_nonce_marker(logical), SpawnNonceMarker::Known(current) if current == nonce)
            {
                return Err(refused());
            }
            Ok(())
        }),
    };
    crate::services::codex_tui::input::try_with_composer_mutation_lock(logical, || {
        host.cleanup_idle(request) == Ok(true)
    })
    .unwrap_or(false)
}

#[cfg(unix)]
fn claude_idle_for_expiry(logical: &str) -> bool {
    use crate::services::claude_tui::activity::{self, Background, Foreground};
    let read = activity::observe(logical);
    read.foreground == Foreground::Idle && read.background == Background::Clear && read.current()
}

#[cfg(unix)]
fn composer_empty(provider: &ProviderKind, capture: &str) -> bool {
    if *provider == ProviderKind::Claude {
        let plain = crate::services::codex_tui::input::strip_ansi_escape_sequences(capture);
        crate::services::claude_tui::busy_inject::empty_without_stash(capture)
            && !crate::services::claude::herdr_turn::composer::dialog_open(&plain)
            && crate::services::tmux_common::tmux_capture_indicates_claude_tui_ready_for_input(
                &plain,
            )
    } else {
        use crate::services::codex_tui::busy_inject::screen::{self, Composer};
        let state = screen::read(capture);
        !state.modal
            && !state.queued
            && !state.attachments
            && state.composer == Composer::Empty
            && screen::delivery_veto(capture).is_none()
    }
}

#[cfg(test)]
#[path = "session_preparation/restore_tests.rs"]
mod tests;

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
