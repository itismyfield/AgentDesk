use super::super::super::mailbox_finish::unwind_unstarted_turn;
use super::intake_turn::replay_start::{OwnedEnd, SetupError};
use super::*;
use crate::services::chat::adk_session::build_namespaced_session_key;
use crate::services::chat::decision_drain;
use crate::services::chat::queue::input_owner::origin::InputOrigin;
use crate::services::turn_host::ExecutionMode;
use crate::services::turn_orchestrator::queued_head::v2_types::StartFailureKind;

mod admission;
pub(in crate::services::chat) use admission::owner_start;
mod replay_start;

mod entrypoints;
pub use entrypoints::*;

#[cfg(unix)]
impl HeadlessTurnReservation {
    pub async fn start_prepared_human(
        self,
        (ctx, shared, token): (&TurnIo, &Arc<SharedData>, &str),
        request: &crate::services::chat::queue::human_input::HumanInputRequest,
        metadata: Option<serde_json::Value>,
    ) -> Result<HeadlessTurnStartOutcome, HeadlessTurnStartError> {
        let name = format!("{}:{}", request.source, request.author_id);
        Box::pin(start_reserved_headless_turn_admitted(
            ctx,
            request.channel_id,
            &request.text,
            &name,
            UserId::new(request.author_id),
            shared,
            token,
            Some(&request.source),
            metadata,
            request.channel_name_hint.clone(),
            None,
            self,
            &mut None,
            true,
        ))
        .await
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn start_reserved_headless_turn_admitted(
    gateway: &TurnIo,
    channel_id: ChannelId,
    prompt: &str,
    request_owner_name: &str,
    request_owner: UserId,
    shared: &Arc<SharedData>,
    token: &str,
    source: Option<&str>,
    metadata: Option<serde_json::Value>,
    channel_name_hint: Option<String>,
    is_dm_hint: Option<bool>,
    reservation: HeadlessTurnReservation,
    owner: &mut Option<super::OwnerTurn>,
    prepared_hosted: bool,
) -> Result<HeadlessTurnStartOutcome, HeadlessTurnStartError> {
    let reject = |kind: StartFailureKind, reason| {
        #[cfg(unix)]
        if let Some(owner) = owner.as_ref() {
            owner.reject_start(kind, "invalid_target");
        }
        #[cfg(windows)]
        let _ = kind;
        HeadlessTurnStartError::InvalidTarget(reason)
    };
    if is_dm_hint == Some(true) || metadata.as_ref().is_some_and(retired_dm_target) {
        return Err(reject(
            StartFailureKind::EndpointNotLocal,
            "DM turn targets are retired".into(),
        ));
    }
    let prompt = if decision_drain::is_approved(prompt) || reservation.preserve_prompt_whitespace {
        prompt
    } else {
        prompt.trim()
    };
    if prompt.trim().is_empty() && !reservation.opening {
        return Err(HeadlessTurnStartError::Internal(
            "prompt is required".to_string(),
        ));
    }

    let reservation = if owner.is_none() {
        reservation.for_input(channel_id, source, metadata.as_ref())
    } else {
        reservation
    };
    let user_msg_id = reservation.user_msg_id;
    if adk_runtime::services::remote_agent_mailbox::local_input_excluded(
        shared.pg_pool.as_ref(),
        channel_id.get(),
        user_msg_id.get(),
    )
    .await
    .map_err(|error| HeadlessTurnStartError::Internal(error.to_string()))?
    {
        return Err(reject(
            StartFailureKind::EndpointNotLocal,
            crate::config::remote_agents::LOCAL_BLOCKED.into(),
        ));
    }
    let (settings_provider, allowed_tools) = {
        let settings = shared.settings.read().await;
        (settings.provider.clone(), settings.allowed_tools.clone())
    };
    let early_channel_name = super::intake_turn::session_channel_name(shared, channel_id).await;
    let selected = owner
        .is_none()
        .then(|| shared.turn_io(channel_id))
        .flatten();
    let io = selected.as_ref().unwrap_or(gateway);
    let early_thread_parent =
        session_runtime::resolve_thread_parent_and_record(io, channel_id).await;
    let expected_parent = metadata_parent_channel_id(metadata.as_ref());
    if ((reservation.http_input && is_dm_hint == Some(false))
        || (owner.is_some() && expected_parent.is_some()))
        && early_thread_parent.as_ref().map(|parent| parent.0) != expected_parent
    {
        return Err(HeadlessTurnStartError::Internal(
            "thread_parent_unverified".into(),
        ));
    }
    if early_thread_parent
        .as_ref()
        .is_some_and(|(parent, _)| crate::config::remote_agents::binding(parent.get()).is_some())
    {
        return Err(reject(
            StartFailureKind::EndpointNotLocal,
            crate::config::remote_agents::LOCAL_BLOCKED.into(),
        ));
    }
    let early_resolved_channel_name = if early_channel_name.is_none() && channel_name_hint.is_none()
    {
        match &early_thread_parent {
            Some((id, parent)) if shared.provider.supports_tui_hosting() => {
                let name = parent.clone().unwrap_or_else(|| id.to_string());
                Some(session_runtime::synthetic_thread_channel_name(
                    &name, channel_id,
                ))
            }
            _ => resolve_channel_category(io, None, channel_id).await.0,
        }
    } else {
        None
    };
    let binding_name = if early_thread_parent.is_some() && is_dm_hint == Some(false) {
        None
    } else {
        early_channel_name
            .as_deref()
            .or(channel_name_hint.as_deref())
            .or(early_resolved_channel_name.as_deref())
            .or(
                super::super::super::adk_session::registered_channel_fallback_name(
                    channel_id,
                    &settings_provider,
                )
                .as_deref(),
            )
            .map(str::to_owned)
    };
    let mut resolved_role_binding = resolve_thread_role_binding(
        channel_id,
        binding_name.as_deref(),
        early_thread_parent.as_ref(),
    );
    if resolved_role_binding.role_binding.is_none() && early_thread_parent.is_none() {
        resolved_role_binding.role_binding = metadata_parent_channel_id(metadata.as_ref())
            .and_then(|parent_id| direct_role_binding(parent_id, None));
    }
    let memory_scope_channel_id = resolved_role_binding.memory_channel_id(channel_id);
    let role_binding = resolved_role_binding.role_binding.take();
    let mut provider = role_binding
        .as_ref()
        .and_then(|binding| binding.provider.clone())
        .unwrap_or(settings_provider);
    let target_channel = expected_parent
        .or_else(|| early_thread_parent.as_ref().map(|p| p.0))
        .unwrap_or(channel_id);
    if provider != shared.provider
        && shared.provider.is_supported()
        && let (Some(pool), Some(role)) = (&shared.pg_pool, &role_binding)
        && let Some(bound) = crate::db::agents::load_agent_channel_bindings_pg(pool, &role.role_id)
            .await
            .map_err(|e| HeadlessTurnStartError::Internal(e.to_string()))?
        && bound
            .switchable_channel()
            .is_some_and(|id| crate::config::channel_snowflake(id) == Some(target_channel.get()))
    {
        provider = shared.provider.clone();
    }
    if provider != shared.provider {
        return Err(reject(
            StartFailureKind::ProviderUnsupported,
            format!(
                "headless provider mismatch: mailbox={} execution={}",
                shared.provider.as_str(),
                provider.as_str()
            ),
        ));
    }
    if provider == ProviderKind::Antigravity
        && let Some(remote) = crate::services::tui_o::cutover::intake_route::unread_writer(
            provider.as_str(),
            channel_id.get(),
        )
    {
        return Err(HeadlessTurnStartError::Internal(format!(
            "agy ACP home {} is remote",
            remote.owner
        )));
    }
    let hash = shared.token_hash.as_str();
    let context = (shared.pg_pool.as_ref(), &provider, hash);
    let thread = Selection::thread(context, channel_id, early_thread_parent.as_ref())
        .await
        .map_err(|e| HeadlessTurnStartError::Internal(e.to_string()))?;
    let replay_request = replay_start::Request {
        shared,
        provider: &provider,
        channel: channel_id,
        text: prompt,
        owner: request_owner,
        owner_name: request_owner_name,
        source,
        metadata: metadata.as_ref(),
        reservation,
    };
    if let Some(outcome) = replay_request.early().await? {
        if let Some(owner) = owner.take() {
            owner.settle(OwnedEnd::HandOff).await;
        }
        return Ok(outcome);
    }
    let local_channel = early_thread_parent.as_ref().map_or(channel_id, |p| p.0);
    let cold_parent_name = early_thread_parent
        .as_ref()
        .and_then(|(_, name)| name.as_deref())
        .filter(|_| early_channel_name.is_none());
    let resolved_channel_name_for_session = channel_name_hint
        .clone()
        .or(early_channel_name)
        .or(early_resolved_channel_name)
        .or_else(|| {
            super::super::super::adk_session::registered_channel_fallback_name(
                channel_id, &provider,
            )
        });
    let initial_mode = if early_thread_parent.is_some() {
        ExecutionMode::for_channel(&provider, channel_id.get())
    } else {
        ExecutionMode::for_request(
            &provider,
            channel_id.get(),
            resolved_channel_name_for_session.as_deref(),
        )
    };
    let planned_name = match early_thread_parent {
        Some(_) => &channel_name_hint,
        None => &resolved_channel_name_for_session,
    };
    let refusal = replay_request
        .refusal(planned_name.as_deref(), cold_parent_name, initial_mode)
        .await;
    let recorded_candidate = replay_request.recorded_candidate()?;
    let recorded_ready = recorded_candidate.is_some();
    if reservation.agy_compact && !recorded_ready {
        return Err(HeadlessTurnStartError::InvalidTarget(
            "agy recorded writer unavailable".into(),
        ));
    }
    let refusal = replay_request.host_refusal(refusal, recorded_ready, local_channel);
    let http_input = reservation.http_input;
    let mut queue_only = false;
    if !prepared_hosted && let Some(refusal) = &refusal {
        if http_input && *refusal == crate::services::turn_host::HostedRefusal::OWriterNotReady {
            queue_only = true;
        } else {
            #[cfg(unix)]
            if let Some(owner) = owner.as_ref() {
                owner.refused(refusal.clone());
            }
            return Err(HeadlessTurnStartError::InvalidTarget(refusal.to_string()));
        }
    }
    if http_input && recorded_ready && owner.is_none() && !queue_only {
        use crate::services::agy_acp::recorded_steering::SteeringOffer;
        match Box::pin(replay_request.steer()).await {
            Some(SteeringOffer::Joined) => {
                return Ok(HeadlessTurnStartOutcome::injected(
                    reservation.turn_id(channel_id),
                ));
            }
            Some(SteeringOffer::Held) => {
                return Err(HeadlessTurnStartError::Internal(
                    "ACP steering ownership unconfirmed".into(),
                ));
            }
            Some(SteeringOffer::Queue) => queue_only = true,
            None => {}
        }
    }
    if owner.is_none()
        && !reservation.inputless()
        && let Some(outcome) = owner_start(
            (shared, channel_id, &reservation),
            prompt,
            (request_owner.get(), request_owner_name),
            (source, metadata.as_ref()),
            (resolved_channel_name_for_session.as_deref(), is_dm_hint),
        )
        .await
    {
        return outcome;
    }
    if prepared_hosted && let Some(refusal) = refusal {
        return Err(HeadlessTurnStartError::InvalidTarget(refusal.to_string()));
    }
    if queue_only {
        if let Some(owner) = owner.take() {
            owner.hold_before_submit("writer_not_ready").await;
            return Err(HeadlessTurnStartError::original_start_deferred());
        }
        if reservation.agy_compact {
            return Err(HeadlessTurnStartError::Conflict(
                "agy recorded writer unavailable".into(),
            ));
        }
        return Box::pin(replay_request.enqueue()).await;
    }
    if http_input
        && owner.is_none()
        && !reservation.agy_compact
        && let Some(outcome) = Box::pin(replay_request.offer_busy()).await?
    {
        return Ok(outcome);
    }
    if owner.is_none() && !reservation.opening && !(recorded_ready && reservation.agy_compact) {
        return Err(HeadlessTurnStartError::InvalidTarget(
            crate::services::turn_host::HostedRefusal::HostUnconfigured.to_string(),
        ));
    }
    let ready = match shared.reset_pending(channel_id).await {
        Ok(true) => shared.finish_pending_clear(io, channel_id).await,
        Ok(false) => true,
        Err(_) => false,
    };
    if !ready {
        if let Some(owner) = owner.take() {
            owner.hold_before_submit("provider_reset_pending").await;
        }
        return Err(HeadlessTurnStartError::original_start_deferred());
    }
    let claimed = super::super::turn_start::claim_reserved_headless_turn(
        shared,
        channel_id,
        request_owner,
        &reservation,
        owner.as_ref().map(|owner| owner.claim().front().clone()),
    )
    .await;
    let (session_transition_guard, cancel_token) = match claimed {
        Ok(claim) => claim,
        Err(busy) => {
            if let Some(owner) = owner.take() {
                owner.hold_before_submit("headless_turn_claim_lost").await;
                return Err(HeadlessTurnStartError::original_start_deferred());
            }
            if http_input && !reservation.agy_compact {
                return Box::pin(replay_request.enqueue()).await;
            }
            return Err(busy.into());
        }
    };
    if !reservation.opening {
        crate::services::chat::increment_global_active(shared, "headless_turn_start");
    }
    let existing = {
        let mut data = shared.core.lock().await;
        load_session_runtime_state(&mut data.sessions, channel_id)
            .filter(|s| thread.accepts(&s.2))
            .inspect(|_| {
                if let Some(channel_name) = resolved_channel_name_for_session.as_ref()
                    && let Some(session) = data.sessions.get_mut(&channel_id)
                    && session.channel_name.is_none()
                {
                    session.channel_name = Some(channel_name.clone());
                }
            })
    };
    let (state, auto_start_provider_isolated) = match existing {
        Some(info) => (info, false),
        None => {
            let workspace = thread.cwd.clone().or_else(|| {
                resolve_headless_workspace(
                    channel_id,
                    resolved_channel_name_for_session.as_deref(),
                    early_thread_parent.as_ref(),
                    metadata.as_ref(),
                )
            });
            let Some(workspace_path) = workspace
                .as_deref()
                .map(std::path::Path::new)
                .filter(|p| p.is_dir())
            else {
                drop(session_transition_guard);
                unwind_unstarted_turn(shared, channel_id, &cancel_token).await;
                #[cfg(unix)]
                if let Some(owner) = owner.as_ref()
                    && (thread.cwd.is_some() || early_thread_parent.is_some())
                {
                    owner.missing_workspace();
                }
                let notice = session_runtime::missing_workspace_notice(workspace.as_deref());
                return Err(HeadlessTurnStartError::Internal(notice));
            };
            let canonical = workspace_path
                .canonicalize()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|_| workspace_path.display().to_string());
            #[cfg(unix)]
            let resident = owner.as_ref().and_then(OwnerTurn::resident);
            #[cfg(not(unix))]
            let resident = None;
            let deadline = crate::utils::bridge_deadline::current();
            let isolate = super::provider_isolation::requires_provider_worktree_isolation(
                channel_id,
                resolved_channel_name_for_session.as_deref(),
            );
            let (wt_info, isolated) = select_auto_start_folder(
                (shared.pg_pool.as_ref(), &shared.token_hash, &provider),
                &shared.core,
                (
                    channel_id,
                    target_channel.get(),
                    early_thread_parent.is_some() || expected_parent.is_some(),
                ),
                (
                    resolved_channel_name_for_session.as_deref(),
                    &canonical,
                    thread.cwd.as_deref(),
                    isolate,
                ),
                resident,
                deadline,
            )
            .await;
            let selected_wt = wt_info.is_some() || thread.workspace.is_some();
            let eff_path = wt_info
                .as_ref()
                .map_or_else(|| canonical.clone(), |wt| wt.worktree_path.clone());
            let (info, isolated, raced) = {
                let mut data = shared.core.lock().await;
                if let Some(info) = load_session_runtime_state(&mut data.sessions, channel_id)
                    .filter(|s| thread.accepts(&s.2))
                {
                    (info, false, true)
                } else {
                    let session = data.session_entry(channel_id);
                    session.current_path = Some(eff_path.clone());
                    if session.channel_name.is_none() {
                        session.channel_name = resolved_channel_name_for_session;
                    }
                    session.channel_id = Some(channel_id.get());
                    session.last_active = tokio::time::Instant::now();
                    session.worktree = wt_info;
                    if isolated {
                        session.clear_provider_session();
                        session.memento_context_loaded = false;
                    }
                    (
                        (
                            session.session_id.clone(),
                            session.memento_context_loaded,
                            eff_path.clone(),
                        ),
                        isolated,
                        false,
                    )
                }
            };
            if !raced
                && selected_wt
                && let Some(key) = build_adk_session_key(shared, channel_id, &provider, None).await
            {
                super::super::super::session_runtime::restore_cwd::persist_session_cwd_to_db(
                    shared, &provider, &key, channel_id, &eff_path, deadline,
                )
                .await;
                if isolated {
                    super::super::super::adk_session::clear_provider_session_id(
                        &key,
                        shared.api_port,
                    )
                    .await;
                }
            }
            (info, isolated)
        }
    };
    let reason = if state.0.is_some() {
        "runtime_cached_provider_session"
    } else if auto_start_provider_isolated {
        "provider_channel_worktree_isolated"
    } else {
        "no_runtime_provider_session"
    };

    let mut channel_input =
        super::intake_turn::race_loss::ChannelInput::new(shared, channel_id, Vec::new(), false);
    let session_was_cleared = if reservation.inputless() {
        shared
            .core
            .lock()
            .await
            .sessions
            .get(&channel_id)
            .is_some_and(|s| s.cleared)
    } else {
        channel_input.take().await
    };

    let continues = reservation.opening
        || source == Some(crate::services::turn_orchestrator::effort_intent::SOURCE);
    let mut session = Selection::settle(
        (io, shared, &provider),
        (channel_id, early_thread_parent.as_ref()),
        thread,
        state,
        reason,
        (!continues).then_some((&session_transition_guard, Some(&cancel_token))),
    )
    .await;
    session.cleared = session_was_cleared;
    let resumed = session
        .resume(
            (shared, &provider, channel_id),
            &session_transition_guard,
            Some(&cancel_token),
        )
        .await;
    if let Err(reason) = resumed {
        channel_input.deferred(&cancel_token, None).await;
        drop(session_transition_guard);
        unwind_unstarted_turn(shared, channel_id, &cancel_token).await;
        #[cfg(unix)]
        if let Some(owner) = owner.take() {
            owner.hold_before_submit(reason).await;
        }
        return Err(HeadlessTurnStartError::original_start_deferred());
    }
    #[cfg(unix)]
    if session.expired
        && let Some(owner) = owner.as_mut()
    {
        owner.guard_expired_start();
    }
    drop(session_transition_guard);
    let receipt = session
        .tmux
        .as_deref()
        .map(|name| build_namespaced_session_key(&shared.token_hash, &provider, name));
    let mut turn = ExecutionContext::new(
        provider.clone(),
        channel_id.get(),
        request_owner.get(),
        user_msg_id.get(),
        if http_input {
            decision_drain::turn_input(prompt)
        } else {
            prompt.to_string()
        },
    );
    turn.delivery_bot = metadata_delivery_bot(metadata.as_ref());
    turn.silent_turn = metadata_silent_flag(metadata.as_ref());
    turn.receive(
        crate::services::agents::input_result::metadata_receipt_origins(metadata.as_ref()),
        InputOrigin::person_wrote(source, metadata.as_ref(), request_owner.get()),
    );
    let context = PromptContext {
        trigger: build_headless_trigger_context(source, metadata.as_ref()),
        reply: None,
        thread_starter: false,
        profiles: PromptProfiles::foreground(session.dispatch)
            .with_delegation_origin(metadata.as_ref()),
    };
    let cache = shared.http.channel_cache();
    let mut start = TurnStart {
        io,
        cache: cache.as_ref(),
        shared,
        token,
        provider: &provider,
        channel: channel_id,
        author: (request_owner, request_owner_name),
        text: prompt,
        role: role_binding.as_ref(),
        memory_scope: memory_scope_channel_id,
        parent: early_thread_parent.as_ref(),
        allowed_tools,
        channel_input,
        session,
        cancel: cancel_token.clone(),
        owner: owner.take(),
        recorded: recorded_candidate,
        headless: true,
        discord_human: false,
        compact: reservation.agy_compact,
        opening: reservation.opening,
    };
    let prepared = match start.prepare(context, turn, None).await {
        Ok(prepared) => prepared,
        Err(refused) => {
            unwind_unstarted_turn(shared, channel_id, &cancel_token).await;
            *owner =
                super::intake_turn::replay_start::pending_setup(start.owner.take(), &cancel_token)
                    .await;
            if let Unprepared::Rejected(reason @ Unprepared::UPLOAD_REJECTED) = refused {
                if let Some(owner) = owner.take() {
                    owner.hold_before_submit("upload_rejected").await;
                }
                return Err(HeadlessTurnStartError::SetupFailed(reason.into()));
            }
            if let Some(owner) = owner.take() {
                refused.settle(owner, io, channel_id).await;
            }
            return Err(match refused {
                Unprepared::Retry(error) => HeadlessTurnStartError::Internal(error),
                Unprepared::Rejected(reason) => {
                    HeadlessTurnStartError::InvalidTarget(reason.into())
                }
            });
        }
    };
    let turn_id = reservation.turn_id(channel_id);
    let checked = replay_request
        .checked_start(&cancel_token, &mut start.channel_input)
        .await;
    if checked.is_err() {
        *owner = super::intake_turn::replay_start::pending_setup(start.owner.take(), &cancel_token)
            .await;
    }
    if !checked? {
        if let Some(owner) = start.owner.take() {
            owner.settle(OwnedEnd::HandOff).await;
        }
        return Ok(HeadlessTurnStartOutcome::consumed(turn_id));
    }
    let running = match start.launch(prepared, false, None).await {
        Ok(running) => running,
        Err(super::intake_turn::SetupRefused {
            turn,
            error,
            owner: Some(owner),
            ..
        }) => {
            let settle = super::intake_turn::replay_start::settle_owner_setup;
            settle(&io.replay, shared, &turn, &cancel_token, owner, error).await;
            return Err(HeadlessTurnStartError::original_start_deferred());
        }
        Err(refused) => {
            unwind_unstarted_turn(shared, channel_id, &cancel_token).await;
            if matches!(refused.error, SetupError::TimerWoken) {
                (io.replay.wake)(shared, channel_id.get());
            }
            if let SetupError::AlreadySettled(_) = refused.error {
                return Ok(HeadlessTurnStartOutcome::consumed(turn_id));
            }
            return Err(refused.error.into());
        }
    };
    match running {
        Running::Recorded(turn) => {
            super::agy_recorded::Start::headless(|entry| turn.run(entry)).await?;
        }
        Running::Opened => {}
        Running::Streaming(completion) => drop(completion),
    }
    Ok(HeadlessTurnStartOutcome::started(turn_id, receipt))
}
