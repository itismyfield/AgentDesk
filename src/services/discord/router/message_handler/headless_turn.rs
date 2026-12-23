use super::super::super::mailbox_finish::unwind_unstarted_turn;
#[cfg(unix)]
use super::intake_turn::replay_start::SetupError;
use super::provider_dispatch::producer_panic;
use super::*;
use crate::services::discord::adk_session::build_namespaced_session_key;
use crate::services::discord::decision_drain;
use crate::services::discord::live_bridge;
use crate::services::provider::{ProviderRuntimeExt, session_prompt};

mod admission;
#[cfg(unix)]
use admission::owner_start;
mod replay_start;
use replay_start::take_session_retry_context;

mod launch_settings;
use launch_settings::headless_tmux_session_name;

mod entrypoints;
pub(in crate::services::discord) use entrypoints::*;

/// Each start's resolved role, session key, tmux session, channel name, workspace, source and
/// session.
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) static STARTS_RESOLVED: std::sync::Mutex<Vec<(u64, String)>> =
    std::sync::Mutex::new(Vec::new());

#[allow(clippy::too_many_arguments)]
async fn start_reserved_headless_turn_admitted(
    ctx: &serenity::Context,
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
    // The owner front this start runs as its input, its claim made under the owner's grant.
    owner: Option<super::OwnerTurn>,
    // A prepared delivery retains later host changes under its existing input owner.
    prepared_herdr: bool,
) -> Result<HeadlessTurnStartOutcome, HeadlessTurnStartError> {
    if is_dm_hint == Some(true) || metadata.as_ref().is_some_and(retired_dm_target) {
        return Err(HeadlessTurnStartError::InvalidTarget(
            "DM turn targets are retired".into(),
        ));
    }
    let prompt = if decision_drain::is_approved(prompt) || reservation.preserve_prompt_whitespace {
        prompt
    } else {
        prompt.trim()
    };
    if prompt.is_empty() || (reservation.preserve_prompt_whitespace && prompt.trim().is_empty()) {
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
    {
        return Err(HeadlessTurnStartError::InvalidTarget(
            crate::config::remote_agents::LOCAL_BLOCKED.into(),
        ));
    }
    let placeholder_msg_id = reservation.placeholder_msg_id;
    let (settings_provider, allowed_tools) = {
        let settings = shared.settings.read().await;
        (settings.provider.clone(), settings.allowed_tools.clone())
    };
    let early_channel_name = {
        let data = shared.core.lock().await;
        data.sessions
            .get(&channel_id)
            .and_then(|session| session.channel_name.clone())
    };
    let early_thread_parent =
        session_runtime::resolve_thread_parent_and_record(&ctx.http, channel_id).await;
    if reservation.http_input
        && is_dm_hint == Some(false)
        && early_thread_parent.as_ref().map(|parent| parent.0)
            != metadata_parent_channel_id(metadata.as_ref())
    {
        return Err(HeadlessTurnStartError::Internal(
            "thread_parent_unverified".into(),
        ));
    }
    if early_thread_parent
        .as_ref()
        .is_some_and(|(parent, _)| crate::config::remote_agents::binding(parent.get()).is_some())
    {
        return Err(HeadlessTurnStartError::InvalidTarget(
            crate::config::remote_agents::LOCAL_BLOCKED.into(),
        ));
    }
    let early_resolved_channel_name = if early_channel_name.is_none() && channel_name_hint.is_none()
    {
        let (channel_name, _) = resolve_channel_category(&ctx.http, None, channel_id).await;
        channel_name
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
            .and_then(|parent_id| resolve_role_binding(parent_id, None));
    }
    let recovery_agent = launch_settings::recovery_agent(metadata.as_ref());
    if let Some(agent_id) = recovery_agent {
        resolved_role_binding =
            ResolvedThreadRoleBinding::direct(Some(launch_settings::recovery_role_binding(
                agent_id,
                &settings_provider,
                resolved_role_binding.role_binding.as_ref(),
            )));
    }
    let memory_scope_channel_id = resolved_role_binding.memory_channel_id(channel_id);
    let role_binding = resolved_role_binding.role_binding.take();
    let provider = role_binding
        .as_ref()
        .and_then(|binding| binding.provider.clone())
        .unwrap_or(settings_provider);
    if provider != shared.provider {
        return Err(HeadlessTurnStartError::InvalidTarget(format!(
            "headless provider mismatch: mailbox={} execution={}",
            shared.provider.as_str(),
            provider.as_str()
        )));
    }
    let replay_request = replay_start::Request {
        ctx,
        shared,
        provider: &provider,
        agent: role_binding
            .as_ref()
            .map(|binding| binding.role_id.as_str()),
        channel: channel_id,
        text: prompt,
        owner: request_owner,
        owner_name: request_owner_name,
        token,
        source,
        metadata: metadata.as_ref(),
        channel_hint: channel_name_hint.as_deref(),
        dm_hint: is_dm_hint,
        reservation,
    };
    if let Some(outcome) = replay_request.early().await? {
        return Ok(outcome);
    }
    // Use intake admission before claiming; the driver rechecks the selected host before spawn.
    let pool = shared.pg_pool.as_ref();
    let separate = crate::services::agy_acp::plan::separate_call(&provider, prompt);
    let channel_input = !separate;
    #[cfg(unix)]
    let local_channel = (owner.is_none() && channel_input)
        .then_some(early_thread_parent.as_ref().map_or(channel_id, |p| p.0));
    #[cfg(unix)]
    let mut recorded_candidate = replay_request.recorded_candidate(local_channel.is_some())?;
    #[cfg(unix)]
    let recorded_ready = recorded_candidate.is_some();
    #[cfg(not(unix))]
    let recorded_ready = false;
    let cold_parent_name = early_thread_parent
        .as_ref()
        .and_then(|(_, name)| name.as_deref())
        .filter(|_| early_channel_name.is_none());
    let refusal = async || {
        replay_request.host_refusal(
            replay_request.refusal(cold_parent_name).await,
            recorded_ready || separate,
            #[cfg(unix)]
            local_channel,
        )
    };
    use super::foreign_row::StartCustody;
    let custody = if replay_start::retrying() {
        StartCustody::Exact
    } else if reservation.http_input {
        StartCustody::Http
    } else {
        StartCustody::Caller
    };
    let http_input = custody == StartCustody::Http;
    let mut writer_wait = false;
    if !prepared_herdr && let Some(refusal) = refusal().await {
        if http_input && refusal == crate::services::turn_host::HerdrRefusal::OWriterNotReady {
            writer_wait = true;
        } else {
            #[cfg(unix)]
            if let Some(owner) = owner.as_ref() {
                owner.refused(refusal.clone());
            }
            return Err(HeadlessTurnStartError::InvalidTarget(refusal.to_string()));
        }
    }
    let is_dm = is_dm_hint.unwrap_or(false);
    shared.record_channel_speaker(channel_id, request_owner, request_owner_name, is_dm);
    let live_events = &shared.ui.placeholder_live_events;
    live_events.observe_panel_channel_kind(channel_id, is_dm_hint, None);
    let resolved_channel_name_for_session = channel_name_hint
        .clone()
        .or(early_channel_name)
        .or_else(|| early_resolved_channel_name.clone())
        .or_else(|| {
            super::super::super::adk_session::registered_channel_fallback_name(
                channel_id, &provider,
            )
        });
    #[cfg(unix)]
    if owner.is_none()
        && custody != StartCustody::Exact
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
    if prepared_herdr && let Some(refusal) = refusal().await {
        return Err(HeadlessTurnStartError::InvalidTarget(refusal.to_string()));
    }
    if writer_wait {
        return Box::pin(replay_request.enqueue()).await;
    }
    if http_input && let Some(outcome) = Box::pin(replay_request.offer_busy()).await? {
        return Ok(outcome);
    }
    let identity = (
        provider.clone(),
        role_binding.as_ref().map(|b| b.role_id.clone()),
    );
    let claim = super::super::turn_start::claim_reserved_headless_turn;
    let front = owner.as_ref().map(|owner| owner.front().clone());
    let (session_transition_guard, cancel_token) = match replay_start::wait_for_claim(|| {
        claim(
            shared,
            channel_id,
            request_owner,
            &reservation,
            identity.clone(),
            front.clone(),
        )
    })
    .await
    {
        Ok(claim) => claim,
        Err(busy) => match custody {
            StartCustody::Http => return Box::pin(replay_request.enqueue()).await,
            StartCustody::Exact => return Err(HeadlessTurnStartError::original_start_deferred()),
            StartCustody::Caller => return Err(busy.into()),
        },
    };
    crate::services::discord::increment_global_active(shared, "headless_turn_start");
    let mut selector_generation = None;
    let (mut session_id, mut memento_context_loaded, mut current_path) = {
        let mut data = shared.core.lock().await;
        if let Some(info) = load_session_runtime_state(&mut data.sessions, channel_id) {
            selector_generation = data
                .sessions
                .get(&channel_id)
                .map(|s| s.selector_generation);
            if let Some(channel_name) = resolved_channel_name_for_session.as_ref()
                && let Some(session) = data.sessions.get_mut(&channel_id)
                && session.channel_name.is_none()
            {
                session.channel_name = Some(channel_name.clone());
            }
            info
        } else {
            let workspace = resolve_headless_workspace(
                channel_id,
                resolved_channel_name_for_session.as_deref(),
                early_thread_parent.as_ref(),
                metadata.as_ref(),
            )
            .ok_or_else(|| {
                HeadlessTurnStartError::Internal(format!(
                    "no workspace resolved for headless turn channel {}",
                    channel_id.get()
                ))
            });
            let workspace = match workspace {
                Ok(workspace) => workspace,
                Err(error) => {
                    unwind_unstarted_turn(shared, channel_id, &cancel_token).await;
                    return Err(error);
                }
            };
            let workspace_path = std::path::Path::new(&workspace);
            if !workspace_path.is_dir() {
                unwind_unstarted_turn(shared, channel_id, &cancel_token).await;
                return Err(HeadlessTurnStartError::Internal(format!(
                    "resolved workspace does not exist for headless turn: {workspace}"
                )));
            }
            let canonical = workspace_path
                .canonicalize()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|_| workspace.clone());
            let session = data
                .sessions
                .entry(channel_id)
                .or_insert_with(|| DiscordSession {
                    session_id: None,
                    memento_context_loaded: false,
                    selector_generation: 0,
                    memento_reflected: false,
                    current_path: None,
                    history: Vec::new(),
                    pending_uploads: Vec::new(),
                    cleared: false,
                    channel_name: resolved_channel_name_for_session.clone(),
                    category_name: None,
                    channel_id: Some(channel_id.get()),
                    last_active: tokio::time::Instant::now(),
                    worktree: None,
                    born_generation: super::super::super::runtime_store::process_generation(),
                });
            selector_generation = Some(session.selector_generation);
            session.current_path = Some(canonical.clone());
            if session.channel_name.is_none() {
                session.channel_name = channel_name_hint.clone();
            }
            session.channel_id = Some(channel_id.get());
            session.last_active = tokio::time::Instant::now();
            (
                session.session_id.clone(),
                session.memento_context_loaded,
                canonical,
            )
        }
    };
    let mut session_strategy_reason = if session_id.is_some() {
        "runtime_cached_provider_session"
    } else {
        "no_runtime_provider_session"
    };

    let (pending_uploads, session_was_cleared) = {
        let mut data = shared.core.lock().await;
        data.sessions
            .get_mut(&channel_id)
            .map(|session| {
                let was_cleared = session.cleared;
                session.cleared = false;
                (
                    replay_start::take_uploads(&mut session.pending_uploads),
                    was_cleared,
                )
            })
            .unwrap_or_default()
    };

    let turn_id = reservation.turn_id(channel_id);
    replay_request
        .isolate(
            &mut current_path,
            &mut session_id,
            &mut memento_context_loaded,
            &mut session_strategy_reason,
        )
        .await;
    let dispatch_profile = {
        let data = shared.core.lock().await;
        let channel_name = data
            .sessions
            .get(&channel_id)
            .and_then(|session| session.channel_name.as_deref());
        settings::resolve_dispatch_profile(channel_id, channel_name)
            .unwrap_or(DispatchProfile::Full)
    };

    let fast_mode_channel_id =
        feature_key(shared, &provider, channel_id, early_thread_parent.as_ref()).await;
    replay_request
        .pending_reset(
            fast_mode_channel_id,
            &mut session_id,
            &mut memento_context_loaded,
            &mut session_strategy_reason,
            (&session_transition_guard, Some(&cancel_token)),
        )
        .await;

    let prompt_prep_started = std::time::Instant::now();
    let (channel_name, mut tmux_session_name, category_name) = {
        let data = shared.core.lock().await;
        let channel_name = data
            .sessions
            .get(&channel_id)
            .and_then(|session| session.channel_name.clone())
            .or_else(|| channel_name_hint.clone());
        let tmux_session_name = headless_tmux_session_name(&provider, channel_name.as_deref());
        let category_name = data
            .sessions
            .get(&channel_id)
            .and_then(|session| session.category_name.clone());
        (channel_name, tmux_session_name, category_name)
    };
    let (adk_session_key, canonical_registration) =
        replay_request.register(&mut tmux_session_name).await;
    let session_retry_context =
        take_session_retry_context(shared, channel_id, Some(&turn_id)).await;
    let retry_context = session_retry_context.as_ref();
    let reply_context = retry_context.map(|c| c.formatted_context.clone());
    let lead = crate::services::imsg_reply::with_started_contract;
    let reply_context = replay_start::reply(lead(reply_context, source, metadata.as_ref()));
    let mut fresh_recovery = recovery_agent.is_some() && !replay_start::retrying();
    if fresh_recovery {
        let boundary = record_fresh_session_context_boundary(
            shared,
            &provider,
            channel_id,
            super::super::super::previous_provider_session::Selection {
                key: adk_session_key.as_deref(),
                session_id: session_id.as_deref(),
                cwd: Some(std::path::Path::new(&current_path)),
                logical: tmux_session_name.as_deref(),
            },
        )
        .await;
        if let Err(error) = boundary {
            unwind_unstarted_turn(shared, channel_id, &cancel_token).await;
            return Err(HeadlessTurnStartError::Internal(format!(
                "failed to persist recovery context boundary: {error}"
            )));
        }
        clear_codex_goal_start_provider_session(
            shared,
            channel_id,
            adk_session_key.as_deref(),
            &mut session_id,
            &mut memento_context_loaded,
            &mut session_strategy_reason,
        )
        .await;
        session_strategy_reason = "agent_recovery_fresh_session";
        if let Some(ref tmux_session) = tmux_session_name
            && owner.is_none()
        {
            crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(tmux_session);
        }
    }
    if session_id.is_none() {
        selector_generation = shared
            .core
            .lock()
            .await
            .sessions
            .get(&channel_id)
            .map(|s| s.selector_generation);
        if fresh_recovery {
            tracing::info!(
                channel_id = channel_id.get(),
                "skipping provider session restore for a fresh agent recovery turn"
            );
        } else {
            super::intake_turn::session_preparation::restore_cached(
                shared,
                &provider,
                channel_id,
                &mut super::input_payload::SessionRestore {
                    selector_generation,
                    session_id: &mut session_id,
                    memento_context_loaded: &mut memento_context_loaded,
                    reason: &mut session_strategy_reason,
                    cleared: session_was_cleared,
                    session_key: adk_session_key.as_deref(),
                    tmux: tmux_session_name.as_deref(),
                },
            )
            .await;
        }
    }
    use crate::services::discord::previous_provider_session::{self, ExpiryTarget};
    let expired_provider_session = if !fresh_recovery && !session_was_cleared {
        match Box::pin(previous_provider_session::expire_before_resume(
            shared,
            &provider,
            channel_id,
            ExpiryTarget {
                cwd: &current_path,
                key: adk_session_key.as_deref(),
                logical: tmux_session_name.as_deref(),
                transition: &session_transition_guard,
                current: Some(&cancel_token),
                queued: None,
            },
            (
                &mut session_id,
                &mut memento_context_loaded,
                &mut session_strategy_reason,
            ),
        ))
        .await
        {
            Ok(expired) => expired,
            Err(reason) => {
                if !replay_start::retrying() {
                    crate::services::discord::admin_host_guard::return_intake_input(
                        shared,
                        channel_id,
                        (pending_uploads, None),
                    )
                    .await;
                }
                drop(session_transition_guard);
                put_back_session_retry_context(
                    shared,
                    channel_id,
                    session_retry_context.as_ref(),
                    Some(reason),
                )
                .await;
                unwind_unstarted_turn(shared, channel_id, &cancel_token).await;
                #[cfg(unix)]
                if let Some(owner) = owner {
                    owner.defer_expiry(reason).await;
                }
                return Err(HeadlessTurnStartError::original_start_deferred());
            }
        }
    } else {
        false
    };
    fresh_recovery |= expired_provider_session;
    #[cfg(unix)]
    let owner = owner.map(|mut owner| {
        owner.read_late(fresh_recovery);
        if expired_provider_session {
            owner.guard_expired_start();
        }
        owner
    });
    let selected = super::unverified_thread_resume::Selected {
        session_id: &mut session_id,
        memento_context_loaded: &mut memento_context_loaded,
        reason: &mut session_strategy_reason,
    };
    let target = (tmux_session_name.as_deref(), adk_session_key.as_deref());
    super::unverified_thread_resume::apply(shared, &provider, channel_id, target, selected).await;

    cleanup_terminal_delivery_marker_after_turn_start(
        shared,
        channel_id,
        adk_session_key.as_deref(),
    )
    .await;
    shared
        .turn_start_times
        .insert(channel_id, std::time::Instant::now());
    log_session_strategy_diagnostic(
        channel_id,
        &provider,
        dispatch_profile,
        session_strategy_reason,
        session_id.as_deref(),
        adk_session_key.as_deref(),
        tmux_session_name.as_deref(),
        session_retry_context.is_some(),
        memento_context_loaded,
    )
    .await;
    drop(session_transition_guard);

    // General recall stays model-owned; session anchors use the native instruction layer.
    let memory_settings = settings::memory_settings_for_binding(role_binding.as_ref());

    let memory_injection_plan =
        build_memory_injection_plan(&provider, session_id.is_some(), dispatch_profile);
    let codex_restart = provider == ProviderKind::Codex
        && owner
            .as_ref()
            .is_some_and(|owner| owner.restart_operation().is_some())
        && !replay_start::retrying()
        && !fresh_recovery
        && !session_was_cleared;
    #[cfg(unix)]
    let agy_resume = match recorded_candidate.as_mut() {
        Some(candidate)
            if !fresh_recovery
                && !session_was_cleared
                && !replay_start::retrying()
                && session_retry_context.is_none() =>
        {
            candidate
                .prompt_selector(shared, adk_session_key.as_deref())
                .await
        }
        _ => None,
    };
    #[cfg(not(unix))]
    let agy_resume: Option<String> = None;
    let channel_recent_context = load_channel_recent_context(
        shared.pg_pool.as_ref(),
        channel_id,
        agy_resume.as_deref().or(session_id.as_deref()),
        fresh_recovery,
        session_was_cleared,
        false,
        dispatch_profile,
        None,
        session_retry_context.as_ref(),
        codex_restart || agy_resume.is_some(),
    )
    .await;
    let selected_strategy = super::turn_context::panel_strategy(
        session_id.clone(),
        session_strategy_reason,
        channel_recent_context.as_ref(),
        session_retry_context.as_ref(),
    );
    let materialized_uploads =
        match crate::services::cluster::attachment_transfer::materialize::prepare(
            &pending_uploads,
            shared.pg_pool.as_ref(),
        )
        .await
        {
            Ok(uploads) => uploads,
            Err(error) => {
                unwind_unstarted_turn(shared, channel_id, &cancel_token).await;
                return Err(HeadlessTurnStartError::Internal(error));
            }
        };
    let context_prompt = TurnContext {
        provider: &provider,
        session_id: session_id.as_deref(),
        uploads: &materialized_uploads.records,
        trigger: build_headless_trigger_context(source, metadata.as_ref()),
        reply: reply_context.as_deref(),
        recent: channel_recent_context.as_ref(),
        knowledge: memory_injection_plan
            .shared_knowledge_for_context
            .as_deref(),
        author_name: request_owner_name,
        author_id: request_owner,
        user_input: decision_drain::turn_input(prompt),
    }
    .build();

    let discord_context = build_system_discord_context(
        channel_name.as_deref(),
        category_name.as_deref(),
        &provider,
        is_dm,
        early_thread_parent.is_some(),
    );

    let sak_for_system = memory_injection_plan.sak_for_system_prompt();
    let memento_mcp_available = crate::services::mcp_config::provider_has_memento_mcp(&provider);
    let channel_participants = shared.channel_roster(channel_id, request_owner, request_owner_name);
    let recovery_context_for_manifest =
        session_retry_context
            .as_ref()
            .map(|context| RecoveryContextManifestInput {
                raw_context: context.raw_context.as_str(),
                audit_record: context.audit_record.as_ref(),
            });
    let built_system_prompt = build_system_prompt_with_manifest(
        discord_context,
        &channel_participants,
        &current_path,
        channel_id,
        memory_scope_channel_id,
        token,
        role_binding.as_ref(),
        PromptProfiles::headless(dispatch_profile),
        sak_for_system,
        None,
        Some(&memory_settings),
        memento_mcp_available,
        matches!(&provider, ProviderKind::Claude),
        recovery_context_for_manifest.as_ref(),
        channel_recent_context.as_ref(),
        Some(&turn_id),
    );
    let built_system_prompt = built_system_prompt
        .with_session_anchors(crate::services::memory::SessionAnchorRequest {
            settings: &memory_settings,
            provider: &provider,
            current_path: &current_path,
            channel_id: channel_id.get(),
            memory_scope_channel_id: memory_scope_channel_id.get(),
            role_id: role_binding
                .as_ref()
                .map(|binding| binding.role_id.as_str()),
            session_id: session_id.as_deref(),
            fresh: fresh_recovery || session_was_cleared,
        })
        .await;
    let system_prompt_owned = built_system_prompt.for_launch(
        (shared, &provider, channel_id, &turn_id),
        Some((cancel_token.as_ref(), None)),
        channel_recent_context,
    );
    let prompt_prep_duration_ms = prompt_prep_started.elapsed().as_millis();
    let memory_backend_label = memory_settings.backend.as_str();
    let provider_label = provider.as_str();
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::info!(
        "  [{ts}] [prompt-prep] headless channel={} provider={} dispatch={} memory_backend={} reused_session={} duration_ms={}",
        channel_id.get(),
        provider_label,
        dispatch_profile_label(dispatch_profile),
        memory_backend_label,
        session_id.is_some(),
        prompt_prep_duration_ms
    );
    // #1085: same session-reuse counter as the foreground path so headless (background-trigger) turns are reflected in the reuse-rate metric.
    crate::services::observability::metrics::record_session_entry(
        channel_id.get(),
        provider_label,
        session_id.is_some(),
    );

    let prelaunch_runtime_kind = prelaunch_runtime_kind_for_managed_session(
        &provider,
        tmux_session_name.is_some(),
        Some(channel_id.get()),
    );
    #[cfg(unix)]
    reconcile_managed_tmux_runtime_kind_for_config(
        shared,
        &provider,
        channel_id,
        adk_session_key.as_deref(),
        tmux_session_name.as_deref(),
        prelaunch_runtime_kind,
    )
    .await;

    let (model_for_turn, model_for_status, effort_for_turn) = launch_settings::models_for_turn(
        shared,
        (channel_id, role_binding.as_ref()),
        &provider,
        metadata.as_ref(),
    )
    .await;
    let adk_session_name = channel_name.clone();
    let adk_session_info =
        derive_adk_session_info(Some(prompt), channel_name.as_deref(), Some(&current_path));
    let adk_thread_channel_id = adk_session_name
        .as_deref()
        .and_then(super::super::super::adk_session::parse_thread_channel_id_from_name);
    post_adk_session_status_with_canonical_identity(
        adk_session_key.as_deref(),
        adk_session_name.as_deref(),
        model_for_status.as_deref(),
        if recorded_ready { "idle" } else { "working" },
        &provider,
        Some(&adk_session_info),
        None,
        Some(&current_path),
        None,
        adk_thread_channel_id,
        Some(channel_id),
        role_binding
            .as_ref()
            .map(|binding| binding.role_id.as_str()),
        &shared.token_hash,
        false,
        shared.api_port,
    )
    .await;

    let (inflight_tmux_name, inflight_output_path, inflight_input_fifo, inflight_offset) =
        prelaunch_inflight_runtime_seed_without_codex_raw(
            &provider,
            tmux_session_name.as_deref(),
            prelaunch_runtime_kind,
        );
    let watcher_tmux_name = inflight_tmux_name.clone();
    let receipt = watcher_tmux_name
        .as_deref()
        .map(|name| build_namespaced_session_key(&shared.token_hash, &provider, name));
    let watcher_output_path = prelaunch_watcher_output_path(
        inflight_tmux_name.as_deref(),
        inflight_output_path.as_deref(),
        prelaunch_runtime_kind,
    );

    let mut inflight_state = InflightTurnState::new(
        provider.clone(),
        channel_id.get(),
        channel_name.clone(),
        request_owner.get(),
        user_msg_id.get(),
        placeholder_msg_id.get(),
        if http_input {
            decision_drain::turn_input(prompt)
        } else {
            prompt.to_string()
        },
        session_id.clone(),
        inflight_tmux_name,
        inflight_output_path,
        inflight_input_fifo.clone(),
        inflight_offset,
    );
    replay_request
        .bind_inflight(
            &mut inflight_state,
            &cancel_token,
            adk_session_key.as_deref(),
            prelaunch_runtime_kind,
        )
        .await;
    let prepared = replay_start::Prepared {
        prompt: &context_prompt,
        cwd: &current_path,
        reply: reply_context.as_deref(),
        uploads: &pending_uploads,
        session_key: adk_session_key.as_deref(),
        tmux: tmux_session_name.as_deref(),
    };
    let replay_start = match replay_request
        .checked_start(
            &mut inflight_state,
            prepared,
            &mut session_id,
            &cancel_token,
        )
        .await?
    {
        Some(start) => start,
        None => {
            return Ok(HeadlessTurnStartOutcome::consumed(
                reservation.turn_id(channel_id),
            ));
        }
    };
    let key = adk_session_key.as_deref();
    let provider_execution_context = super::provider_isolation::execution_context(
        &provider,
        role_binding.as_ref(),
        channel_id.get(),
        adk_session_key.clone(),
        tmux_session_name.clone(),
        channel_name.clone(),
    );
    let host = crate::services::turn_host::for_key;
    let existing = || host(pool, &provider, channel_id.get(), key, channel_input);
    #[cfg(unix)]
    let recorded = match replay_request
        .recorded(
            &ctx.http,
            &mut inflight_state,
            super::agy_recorded::Input {
                prompt: &context_prompt,
                system: &system_prompt_owned,
                model: model_for_turn.as_deref(),
                cwd: &current_path,
                allowed_tools: &allowed_tools,
                cancel: &cancel_token,
                context: &provider_execution_context,
            },
            &replay_start,
            recorded_candidate,
        )
        .await
    {
        Ok(recorded) => recorded,
        Err(error) => {
            unwind_unstarted_turn(shared, channel_id, &cancel_token).await;
            if let SetupError::AlreadySettled(_) = error {
                return Ok(HeadlessTurnStartOutcome::consumed(
                    reservation.turn_id(channel_id),
                ));
            }
            return Err(HeadlessTurnStartError::Conflict(error.to_string()));
        }
    };
    #[cfg(unix)]
    let (recorded, turn_host) = match recorded {
        Some((recorded, host)) => (Some(recorded), host),
        None => (None, existing().await),
    };
    #[cfg(not(unix))]
    let turn_host = existing().await;
    emit_planned_session_strategy(
        shared,
        channel_id,
        &turn_id,
        key,
        None,
        (
            (&selected_strategy, &cancel_token),
            &turn_host,
            &provider,
            tmux_session_name.as_deref(),
        ),
    )
    .await;
    #[cfg(unix)]
    if let Some(recorded) = recorded {
        let shared = shared.clone();
        super::agy_recorded::Start::headless(move |entry| async move {
            let _uploads = materialized_uploads;
            let result = Box::pin(recorded.run(shared, replay_start, entry)).await;
            if let Err(error) = &result {
                tracing::warn!(channel_id=channel_id.get(), %error, "agy recorded channel custody held");
            }
            result
        }).await?;
        return Ok(HeadlessTurnStartOutcome::started(turn_id, receipt));
    }
    enum Delivery {
        Writer(super::writer_turn::WriterTurn),
        Bridge(Arc<dyn crate::services::discord::gateway::TurnGateway>),
    }
    let (delivery, submission, original_registration, agy_foreground) = if channel_input
        && owner.is_some()
        && !inflight_state.routine_presentation.isolated_run()
        && super::writer_turn::owns(&provider, channel_id)
    {
        super::intake_turn::inflight_create_log::record_turn_start_origin(
            shared,
            &provider,
            channel_id,
            &inflight_state,
        )
        .await;
        (
            Delivery::Writer(super::writer_turn::WriterTurn::new(
                true,
                selector_generation,
            )),
            None,
            None,
            None,
        )
    } else {
        let replay_gateway = replay_request.gateway(
            &mut inflight_state,
            &pending_uploads,
            &current_path,
            &turn_host,
        );
        let submission = crate::services::discord::inflight::install_managed_submission_boundary(
            &mut inflight_state,
            &turn_host,
        );
        let registration = if http_input {
            inflight_state.followup_reply_context =
                super::super::response_format::merge_reply_contexts(
                    reply_context.clone(),
                    build_headless_trigger_context(source, metadata.as_ref()),
                );
            inflight_state.followup_preserve_on_cancel = true;
            live_bridge::register_or_requeue(shared, &provider, &inflight_state, &cancel_token)
                .await
        } else {
            live_bridge::register_without_requeue(shared, &provider, &inflight_state, &cancel_token)
                .await
        };
        let original_registration = match registration {
            Ok(registration) => registration,
            Err(true) => return Ok(HeadlessTurnStartOutcome::queued(turn_id)),
            Err(false) => return Err(HeadlessTurnStartError::original_start_deferred()),
        };
        let agy_foreground = match replay_request
            .save_inflight_claim(
                &mut inflight_state,
                &cancel_token,
                early_thread_parent.as_ref().map(|(parent, _)| parent.get()),
                custody,
            )
            .await?
        {
            super::foreign_row::Headless::Proceed(foreground) => foreground,
            super::foreign_row::Headless::Queued => {
                return Ok(HeadlessTurnStartOutcome::queued(turn_id));
            }
        };

        let _ = attach_paused_turn_watcher_for_inflight(
            shared,
            ctx.http.clone(),
            &provider,
            channel_id,
            watcher_tmux_name,
            watcher_output_path,
            inflight_offset,
            "turn_start_headless",
            early_thread_parent.map(|(parent_channel_id, _)| parent_channel_id),
            &mut inflight_state,
        )
        .await;
        (
            Delivery::Bridge(replay_gateway),
            submission,
            original_registration,
            agy_foreground,
        )
    };
    let (tx, rx) = mpsc::channel();
    let session_id_clone = session_id.clone();
    let current_path_clone = current_path.clone();
    let cancel_token_clone = cancel_token.clone();

    {
        let script = super::super::super::runtime_store::agentdesk_root()
            .unwrap_or_default()
            .join("scripts/worktree-autosync.sh");
        if script.exists() {
            let ws = current_path.clone();
            let ts = chrono::Local::now().format("%H:%M:%S");
            match std::process::Command::new(&script)
                .arg(&ws)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .output()
            {
                Ok(out) => {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    let msg = stdout.trim();
                    match out.status.code() {
                        Some(0) => tracing::info!("  [{ts}] 🔄 worktree-autosync [{ws}]: {msg}"),
                        Some(1) => {
                            tracing::info!("  [{ts}] ⏭ worktree-autosync [{ws}]: skipped — {msg}")
                        }
                        _ => tracing::warn!("  [{ts}] ⚠ worktree-autosync [{ws}]: error — {msg}"),
                    }
                }
                Err(error) => tracing::warn!(
                    "  [{ts}] ⚠ worktree-autosync: failed to run for headless turn — {error}"
                ),
            }
        }
    }

    let native_fast_mode_override = native_fast_mode_override_for_turn(
        &provider,
        super::super::super::commands::channel_fast_mode_setting(shared, fast_mode_channel_id)
            .await,
    );
    let codex_goals_override = codex_goals_override_for_turn(
        &provider,
        super::super::super::commands::channel_codex_goals_setting(shared, fast_mode_channel_id)
            .await,
    );
    let ctx_thresholds =
        super::super::super::adk_session::fetch_context_thresholds(shared.pg_pool.as_ref()).await;
    let compact_percent = ctx_thresholds.compact_pct_for(&provider);
    let model_context_window = provider.resolve_context_window(model_for_turn.as_deref());
    let compact_percent_for_claude = Some(ctx_thresholds.compact_pct_for(&provider));
    let compact_lower_bound_tokens = ctx_thresholds.compact_lower_bound_tokens;
    let compact_token_limit_for_codex = {
        let cli_config = provider.compact_cli_config(compact_percent, model_context_window);
        cli_config
            .first()
            .map(|(_, value)| value.parse::<u64>().unwrap_or(0))
    };
    // #1088: per-channel prompt-cache TTL (None|5|60). Only consumed by Claude.
    #[cfg(any(test, feature = "test-support"))]
    let seen = (&provider_execution_context, &current_path, source);
    #[cfg(any(test, feature = "test-support"))]
    let seen = (channel_id.get(), format!("{seen:?} {session_id:?}"));
    #[cfg(any(test, feature = "test-support"))]
    STARTS_RESOLVED.lock().unwrap().push(seen);

    let prompt_owned = prompt.to_string();
    let provider_for_blocking = provider.clone();
    let execution_pool = shared.pg_pool.clone();
    let turn_shared = shared.clone();
    let producer_registration = original_registration.clone();
    let producer = {
        let codex_observation = super::provider_dispatch::observe_codex_turn(
            &provider,
            channel_id.get(),
            tmux_session_name.as_deref(),
            &turn_host,
            &cancel_token,
        )
        .await;
        let teardown_clearance = super::super::super::turn_teardown_clearance::for_turn(
            shared.pg_pool.as_ref(),
            &provider,
            channel_id.get(),
            adk_session_key.as_deref(),
            tmux_session_name.as_deref(),
        )
        .await;
        super::typing_indicator::start_launched_turn(
            shared,
            ctx.http.clone(),
            &provider,
            &inflight_state,
            &turn_host,
        );
        #[cfg(unix)]
        let native_context =
            crate::services::discord::turn_finalizer::native_effects::execution_context(
                &inflight_state,
            );
        tokio::task::spawn_blocking(move || {
            let prompt_capture = session_prompt::Scope::enter(&cancel_token_clone);
            let _original_registration = producer_registration;
            let _upload_lifetime = materialized_uploads;
            let result = crate::services::platform::with_provider_execution_context(
                provider_execution_context,
                || {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        if expired_provider_session
                            && owner.is_none()
                            && !super::provider_dispatch::permits_cold_dispatch(
                                &turn_host,
                                tmux_session_name.as_deref(),
                            )
                        {
                            return Err("NotSent(\"expired_session_host_changed\")".into());
                        }
                        super::provider_dispatch::execute(
                            super::provider_dispatch::StreamingTurn {
                                #[cfg(unix)]
                                native_context: Some(native_context),
                                pool: execution_pool.as_ref(),
                                registration_origin: canonical_registration.then_some(false),
                                agy_foreground,
                                shared: Some(&turn_shared),
                                provider: &provider_for_blocking,
                                prompt: &context_prompt,
                                session_id: session_id_clone.as_deref(),
                                working_dir: &current_path_clone,
                                system_prompt: Some(&system_prompt_owned),
                                allowed_tools: &allowed_tools,
                                cancel: cancel_token_clone,
                                codex_observation: codex_observation.as_ref(),
                                tmux_session_name: tmux_session_name.as_deref(),
                                teardown: teardown_clearance.as_ref(),
                                host: &turn_host,
                                channel_id: channel_id.get(),
                                model: model_for_turn.as_deref(),
                                native_fast_mode: native_fast_mode_override,
                                effort: effort_for_turn.as_deref(),
                                codex_goals: codex_goals_override,
                                compact_percent: compact_percent_for_claude,
                                compact_lower_bound_tokens,
                                compact_token_limit: compact_token_limit_for_codex,
                                dispatch_type: None,
                                force_fresh: fresh_recovery,
                                submission: submission.as_ref(),
                            },
                            replay_start,
                            tx.clone(),
                            owner,
                        )
                    }))
                },
            );

            let succeeded = matches!(&result, Ok(Ok(())));
            match result {
                Ok(Ok(())) => prompt_capture.success(),
                Ok(Err(error)) => {
                    tracing::warn!("  [headless streaming] Error: {}", error);
                    let message = super::provider_dispatch::producer_error(
                        submission.as_ref(),
                        channel_id.get(),
                        error,
                    );
                    if let Some(message) = message {
                        let _ = tx.send(message);
                    }
                }
                Err(info) => drop(tx.send(producer_panic("headless streaming", info))),
            }
            succeeded
        })
    };

    let gateway = match delivery {
        Delivery::Bridge(gateway) => gateway,
        Delivery::Writer(writer) => {
            drop(writer.finish(
                shared.clone(),
                cancel_token,
                inflight_state,
                rx,
                producer,
                false,
            ));
            return Ok(HeadlessTurnStartOutcome::started(turn_id, receipt));
        }
    };
    spawn_turn_bridge(
        shared.clone(),
        cancel_token,
        rx,
        TurnBridgeContext {
            provider,
            gateway,
            channel_id,
            user_msg_id: Some(user_msg_id),
            user_text_owned: prompt_owned,
            request_owner_name: request_owner_name.to_string(),
            role_binding,
            adk_session_key,
            adk_session_name,
            adk_session_info: Some(adk_session_info),
            adk_cwd: Some(current_path),
            dispatch_id: None,
            dispatch_kind: None,
            memory_recall_usage: crate::services::memory::TokenUsage::default(),
            context_window_tokens: model_context_window,
            context_compact_percent: compact_percent,
            current_msg_id: crate::services::discord::inflight::optional_message_id(
                inflight_state.current_msg_id,
            ),
            response_sent_offset: 0,
            full_response: String::new(),
            tmux_last_offset: Some(inflight_offset),
            selector_generation,
            new_session_id: session_id,
            defer_watcher_resume: false,
            reuse_status_panel_message: false,
            completion_tx: None,
            is_external_input_tui_direct: false, // #3089 A6b: Discord-origin (not external-input)
            inflight_state,
        },
    );

    Ok(HeadlessTurnStartOutcome::started(turn_id, receipt))
}

#[cfg(all(test, unix))]
pub(super) mod replay_start_tests;
