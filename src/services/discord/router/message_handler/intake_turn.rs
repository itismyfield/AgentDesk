use super::super::super::turn_view_reconciler::note_intake_turn_started_current_with_attempt as tv_start_current_with_attempt;
use super::provider_dispatch::producer_panic;
use super::*;
use crate::services::cluster::attachment_transfer::{materialize, uploads::Upload};
use crate::services::discord::commands::{
    ResetStart, channel_fast_mode_setting, reset_provider_session_if_pending, turn_launch_settings,
};
use crate::services::discord::previous_provider_session::{self, ExpiryTarget};
use crate::services::discord::{adk_session, session_identity, session_locator};
use crate::services::provider::session_prompt;
use crate::services::turn_host::{ExecutionMode, TurnHost};

mod adk_thread;
#[cfg(unix)]
use super::agy_recorded;
mod claim_bootstrap;
mod host_refusal;
mod placeholder_handoff;
pub(super) mod race_loss;
pub(super) mod replay_start;
mod retry_prompt;
#[cfg(unix)]
use replay_start::SetupError;
mod runtime_transition;
pub(in crate::services::discord) mod session_preparation;
mod worker_entry;

pub(crate) use {
    self::worker_entry::execute_intake_turn_core,
    crate::services::cluster::intake_turn::IntakeRequest,
};

pub(in crate::services::discord) use crate::services::discord::queue_io::transport::IntakeDeps;

pub(super) async fn handle_text_message(
    deps: &IntakeDeps<'_>,
    request: IntakeRequest,
    (queued_at, queued, owner): (
        Option<std::time::Instant>,
        Option<adk_thread::Route>,
        Option<super::OwnerTurn>,
    ),
    preloaded_uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
    durable_reply_context: bool,
) -> Result<IntakeExecution, Error> {
    // Keep the intake body on the heap so worker and local caller frames stay small.
    Box::pin(async move {
        let _queued_drain = queued_at.is_some();
        let created_at = queued_at.unwrap_or_else(std::time::Instant::now);
        let restore_deadline = crate::utils::bridge_deadline::current();
        let IntakeDeps {
            http,
            cache,
            ctx_for_chained_dispatch: _,
            shared,
            token,
        } = *deps;
        let IntakeRequest {
            intake_outbox_id,
            channel_id,
            user_msg_id,
            source_message_ids,
            busy_followup_retry_user_msg_id,
            request_owner,
            request_owner_name: request_owner_name_owned,
            user_text: user_text_owned,
            reply_to_user_message: _,
            defer_watcher_resume: _,
            wait_for_completion,
            merge_consecutive,
            reply_context,
            has_reply_boundary,
            dm_hint,
            turn_kind,
            prompt_origin,
            preserve_on_cancel,
        } = request;
        let verified_human_origin = prompt_origin.verified_human() && !turn_kind.is_background_trigger();
        let verified_single_human_origin = verified_human_origin && (source_message_ids.is_empty() || source_message_ids.as_slice() == [user_msg_id]);
        let retry_prompt_context = retry_prompt::ingress(reply_context, _queued_drain, durable_reply_context);
        let reply_context = retry_prompt_context.requeue();
        let request_owner_name = request_owner_name_owned.as_str();
        let user_text = user_text_owned.as_str();
        let channel_lookup = adk_runtime::services::discord_http::admitted(channel_id.to_channel(http)).await.ok();
        if super::super::super::resolve_is_dm_channel(
            dm_hint,
            matches!(channel_lookup, Some(serenity::Channel::Private(_))),
        ) {
            return pre_admission_control::handled_locally(owner).await;
        }
        if let Some(channel) = channel_lookup.as_ref() {
            let _ = crate::services::tui_o::cutover::record_discord_channel_read(
                channel_id.get(),
                Ok(channel),
            );
        }
        shared.record_channel_speaker(channel_id, request_owner, request_owner_name, false);
        let (settings_provider, allowed_tools) = {
            let settings = shared.settings.read().await;
            (settings.provider.clone(), settings.allowed_tools.clone())
        };
        #[cfg(unix)]
        let early_channel_name = shared
            .core
            .lock()
            .await
            .sessions
            .get(&channel_id)
            .and_then(|session| session.channel_name.clone());
        let early_thread_parent = super::super::super::resolve_thread_parent(http, channel_id).await;
        #[cfg(unix)]
        let agy_ready = {
            let early_resolved_channel_name = if early_channel_name.is_none() {
                let (channel_name, _) = resolve_channel_category(http, cache, channel_id).await;
                channel_name
            } else {
                None
            };
            let early_role_binding = resolve_thread_role_binding(
                channel_id,
                early_channel_name
                    .as_deref()
                    .or(early_resolved_channel_name.as_deref()),
                early_thread_parent.as_ref(),
            )
            .role_binding;
            let early_provider = early_role_binding
                .as_ref()
                .and_then(|binding| binding.provider.clone())
                .unwrap_or_else(|| settings_provider.clone());
            agy_recorded::admission(
                shared,
                (&early_provider, &settings_provider),
                early_thread_parent.as_ref().map_or(channel_id, |(parent, _)| *parent),
                (channel_id, user_msg_id),
            )
        };
        #[cfg(not(unix))]
        let agy_ready = None;
        let inbound = (channel_id, channel_id, _queued_drain);
        let input = (preloaded_uploads, agy_ready);
        let admitted = host_refusal::admitted_owner_uploads(http, shared, (&settings_provider, channel_lookup.as_ref()), inbound, owner.as_ref(), input);
        let Some(preloaded_uploads) = admitted.await? else {
            return Ok(IntakeExecution::Executed);
        };
        // #5660 [R1]: ordinary inputs own their session state before later awaits.
        let session_info = {
            let mut data = shared.core.lock().await;
            load_session_runtime_state(&mut data.sessions, channel_id)
        };
        let mut pending_uploads = preloaded_uploads;
        let taken = if !pre_admission_control::may_complete_locally(user_text) {
            let (taken_uploads, cleared) =
                pre_admission_control::take_channel_input_state(shared, channel_id).await;
            let count = taken_uploads.len();
            pending_uploads.splice(0..0, taken_uploads);
            #[cfg(any(test, feature = "test-support"))]
            super::super::intake_dispatch::after_upload_take(channel_id).await;
            Some((count, cleared))
        } else {
            None
        };
        let provider = settings_provider;
        let (session_id, memento_context_loaded, current_path, auto_start_provider_isolated) =
            match session_info {
                Some(info) => (info.0, info.1, info.2, false),
                None => 'auto_start: {
                    // Try auto-start from role_map workspace
                    let ch_name = {
                        let data = shared.core.lock().await;
                        data.sessions
                            .get(&channel_id)
                            .and_then(|s| s.channel_name.clone())
                    };
                    let mut workspace = settings::resolve_workspace(channel_id, ch_name.as_deref());
                    if workspace.is_none()
                        && let Some((parent_id, parent_name)) = early_thread_parent.as_ref()
                    {
                        let parent_ch_name = parent_name.clone().or_else(|| {
                            let data = shared.core.try_lock().ok()?;
                            data.sessions
                                .get(parent_id)
                                .and_then(|session| session.channel_name.clone())
                        });
                        workspace = resolve_thread_workspace(
                            channel_id,
                            ch_name.as_deref(),
                            Some(&(*parent_id, parent_ch_name)),
                        );
                        if workspace.is_some() {
                            let ts = chrono::Local::now().format("%H:%M:%S");
                            tracing::info!(
                                "  [{ts}] 🧵 Thread auto-start: inherited workspace from parent channel {}",
                                parent_id
                            );
                        }
                    }
                    if let Some(ws_path) = workspace.filter(|path| std::path::Path::new(path).is_dir()) {
                        let ws = std::path::Path::new(&ws_path);
                        {
                            let canonical = ws
                                .canonicalize()
                                .map(|p| p.display().to_string())
                                .unwrap_or_else(|_| ws_path.clone());
                            // Resolve channel name from Discord API before worktree
                            // creation so the path uses the real name, not "unknown".
                            let (ch_name_api, cat_name) =
                                resolve_channel_category(http, cache, channel_id).await;
                            let ch_name = match super::super::super::resolve_thread_parent(
                                http, channel_id,
                            )
                            .await
                            {
                                Some((_parent_id, parent_name)) => {
                                    let parent =
                                        parent_name.unwrap_or_else(|| format!("{}", _parent_id));
                                    Some(super::super::super::synthetic_thread_channel_name(
                                        &parent, channel_id,
                                    ))
                                }
                                None => ch_name_api.or_else(|| super::super::super::adk_session::registered_channel_fallback_name(channel_id, &provider)),
                            };

                            let (wt_info, provider_isolation_applied) = {
                                let is_thread = early_thread_parent.is_some()
                                    || super::super::super::resolve_thread_parent(http, channel_id)
                                        .await
                                        .is_some();
                                let data = shared.core.lock().await;
                                let conflict =
                                    detect_worktree_conflict(&data.sessions, &canonical, channel_id);
                                drop(data);
                                let provider_isolation_policy =
                                    super::super::super::agentdesk_config::resolve_worktree_isolation_policy(
                                        channel_id,
                                        ch_name.as_deref(),
                                    );
                                let provider_isolation_required =
                                    provider_isolation_policy.as_ref().is_some_and(|policy| {
                                        should_force_provider_worktree_isolation(
                                            policy.non_main_provider_channel,
                                            policy.isolate_override,
                                        )
                                    });
                                let needs_worktree =
                                    is_thread || conflict.is_some() || provider_isolation_required;
                                let mut fresh_worktree = false;
                                let wt_info = if needs_worktree {
                                    let reason = if is_thread {
                                        "thread session"
                                    } else if provider_isolation_required {
                                        "provider isolation"
                                    } else {
                                        "conflict"
                                    };
                                    let ch = ch_name.as_deref().unwrap_or("unknown");
                                    // #3207 (part 2): reuse this channel's EXISTING managed
                                    // worktree when one is persisted, instead of rotating a new
                                    // timestamped worktree every cold start. A rotated worktree
                                    // moves the cwd's claude project dir, so the prior session's
                                    // transcript is gone and `--resume` is structurally impossible
                                    // → fresh session + lost conversation. Reusing the worktree
                                    // keeps the sid's jsonl discoverable so the launch genuinely
                                    // resumes. Same persisted mapping + safety filters as the
                                    // #3011 thread-bootstrap reuse.
                                    let reused = resolve_reusable_worktree(
                                        shared.pg_pool.as_ref(),
                                        &shared.token_hash,
                                        &provider,
                                        ch,
                                        channel_id.get(),
                                        &canonical,
                                        restore_deadline,
                                    ).await;
                                    if let Some((wt, _)) = reused {
                                        let ts = chrono::Local::now().format("%H:%M:%S");
                                        tracing::info!(
                                            "  [{ts}] ↻ Auto-start worktree reused ({reason}): {ch} → {} (branch: {})",
                                            wt.worktree_path,
                                            wt.branch_name
                                        );
                                        Some(wt)
                                    } else {
                                        if let Some(info) = load_session_runtime_state(&mut shared.core.lock().await.sessions, channel_id) {
                                            break 'auto_start (info.0, info.1, info.2, false);
                                        }
                                        match create_git_worktree(&canonical, ch, provider.as_str()) {
                                            Ok((wt_path, branch)) => {
                                                fresh_worktree = true;
                                                let ts = chrono::Local::now().format("%H:%M:%S");
                                                tracing::info!(
                                                    "  [{ts}] 🌿 Auto-start worktree ({reason}): {ch} → {}",
                                                    wt_path
                                                );
                                                Some(WorktreeInfo {
                                                    original_path: canonical.clone(),
                                                    worktree_path: wt_path,
                                                    branch_name: branch,
                                                })
                                            }
                                            Err(_) => None,
                                        }
                                    }
                                } else {
                                    None
                                };
                                let provider_isolation_applied =
                                    provider_isolation_required && fresh_worktree;
                                (wt_info, provider_isolation_applied)
                            };
                            let selected_worktree = wt_info.is_some();
                            let eff_path = wt_info
                                .as_ref()
                                .map(|wt| wt.worktree_path.clone())
                                .unwrap_or_else(|| canonical.clone());
                            {
                                let mut data = shared.core.lock().await;
                                if let Some(info) = load_session_runtime_state(&mut data.sessions, channel_id) {
                                    break 'auto_start (info.0, info.1, info.2, false);
                                }
                                let session = data.session_entry(channel_id);
                                session.current_path = Some(eff_path.clone());
                                session.channel_name = ch_name;
                                session.category_name = cat_name;
                                session.channel_id = Some(channel_id.get());
                                session.last_active = tokio::time::Instant::now();
                                session.worktree = wt_info;
                                if provider_isolation_applied {
                                    session.clear_provider_session();
                                    session.memento_context_loaded = false;
                                }
                            }
                            if selected_worktree
                                && let Some(key) = build_adk_session_key(shared, channel_id, &provider, None).await
                            {
                                super::super::super::session_runtime::restore_cwd::persist_session_cwd_to_db(
                                    shared, &provider, &key, channel_id, &eff_path, restore_deadline,
                                ).await;
                                if provider_isolation_applied {
                                    super::super::super::adk_session::clear_provider_session_id(&key, shared.api_port).await;
                                }
                            }
                            let ts = chrono::Local::now().format("%H:%M:%S");
                            tracing::info!(
                                "  [{ts}] ▶ Auto-started session from workspace: {eff_path}"
                            );
                            let session_state = {
                                let data = shared.core.lock().await;
                                data.sessions
                                    .get(&channel_id)
                                    .map(|s| (s.session_id.clone(), s.memento_context_loaded))
                                    .unwrap_or((None, false))
                            };
                            (
                                session_state.0,
                                session_state.1,
                                eff_path,
                                provider_isolation_applied,
                            )
                        }
                    } else {
                        #[cfg(unix)]
                        if early_thread_parent.is_some() && let Some(owner) = owner.as_ref() {
                            owner.missing_workspace();
                            return Ok(IntakeExecution::Executed);
                        }
                        rate_limit_wait(shared, channel_id).await;
                        let _ = crate::services::discord::http::send_channel_message(http, channel_id, "No active session. Set a workspace in agentdesk.yaml.")
                            .await;
                        return Ok(IntakeExecution::Executed);
                    }
                }
            };
        let add_turn_pending = !super::super::super::is_internal_message_id(user_msg_id);

        let route = queued.unwrap_or(adk_thread::Route { target: channel_id, parent: None, role: None });
        let final_thread_parent = super::super::super::resolve_thread_parent(http, channel_id).await;
        let resolved_role_binding = match adk_thread::turn_binding(
            deps, (channel_id, route), final_thread_parent.as_ref(),
            (&mut pending_uploads, taken),
        ).await {
            Ok(binding) => binding,
            Err(adk_thread::Mismatch::RejectFront) => {
                return pre_admission_control::handled_locally(owner).await;
            }
            Err(adk_thread::Mismatch::KeepFront(reason)) => {
                #[cfg(unix)]
                if let Some(owner) = owner {
                    owner.defer_before_submit(&reason);
                    return Ok(IntakeExecution::Executed);
                }
                if _queued_drain {
                    return Err(host_refusal::hold_queued_uploads(pending_uploads));
                }
                return Err(reason.into());
            }
        };
        let Some(intake_runtime_transition) = runtime_transition::acquire_after_redirect_or_requeue(
            (http, shared, token, &provider),
            channel_id,
            (request_owner, user_msg_id, user_text),
            (&reply_context, has_reply_boundary, merge_consecutive),
            &mut pending_uploads,
            (
                preserve_on_cancel,
                verified_single_human_origin,
                (_queued_drain, route),
            ),
            (session_id, memento_context_loaded, current_path),
        )
        .await?
        else {
            return Ok(IntakeExecution::Executed);
        };
        let reason = if intake_runtime_transition.state.0.is_some() {
            "runtime_cached_provider_session"
        } else if auto_start_provider_isolated {
            "provider_channel_worktree_isolated"
        } else {
            "no_runtime_provider_session"
        };

        let memory_scope_channel_id = resolved_role_binding.memory_channel_id(channel_id);
        let role_binding = resolved_role_binding.role_binding;

        let provider = if route.role.is_some() || super::super::super::e2e_control::is_e2e_channel(channel_id) {
            role_binding
                .as_ref()
                .and_then(|rb| rb.provider.clone())
                .unwrap_or(provider)
        } else {
            provider
        };

        let mut session = Selection::settle(
            (http, shared, &provider),
            (channel_id, final_thread_parent.as_ref()),
            intake_runtime_transition.state.clone(),
            reason,
            Some((intake_runtime_transition.guard(), None)),
        )
        .await;
        let pre_admission_control::PreAdmission::Continue =
            pre_admission_control::resolve(
                (http, shared, &provider, !pending_uploads.is_empty()),
                (channel_id, user_msg_id),
                user_text,
            )
            .await
        else {
            return pre_admission_control::handled_locally(owner).await;
        };
        // #5660 [R2]: classification passed; the mailbox claim still follows below.
        let (taken_upload_count, taken_cleared) = if let Some(taken) = taken {
            taken
        } else {
            let (taken_uploads, cleared) =
                pre_admission_control::take_channel_input_state(shared, channel_id).await;
            let count = taken_uploads.len();
            pending_uploads.splice(0..0, taken_uploads);
            (count, cleared)
        };
        session.cleared = taken_cleared;
        let release = owner.is_none().then(|| {
            crate::services::discord::queue_io::QueueReleaseWatch::observe(shared, &provider, channel_id)
        });
        let queued = (_queued_drain && owner.is_none())
            .then_some((user_msg_id, source_message_ids.as_slice()));
        let resumed = session
            .resume((shared, &provider, channel_id), intake_runtime_transition.guard(), None, queued)
            .await;
        if let Err(reason) = resumed {
            #[cfg(unix)]
            if let Some(owner) = owner {
                pending_uploads.truncate(taken_upload_count);
                host_refusal::restore_expiry_uploads(shared, channel_id, pending_uploads).await;
                drop(intake_runtime_transition);
                owner.defer_expiry(reason).await;
                return Ok(IntakeExecution::Executed);
            }
            drop(intake_runtime_transition);
            #[cfg(not(unix))]
            let _ = (reason, taken_upload_count);
            let release = super::super::intake_dispatch::hand_back_race_lost(_queued_drain, &mut pending_uploads, release)?;
            race_loss::handle_race_loss_enqueue(
                http, shared, token, &provider, channel_id,
                request_owner, user_msg_id, user_text, &reply_context,
                has_reply_boundary, merge_consecutive, &pending_uploads,
                preserve_on_cancel, verified_single_human_origin, race_loss::QueuedIntakeCause::ExpiryDeferred,
                route,
            ).await?;
            if let Some(release) = release {
                release.arm("session_expiry_released");
            }
            return Ok(IntakeExecution::Executed);
        }
        #[cfg(unix)]
        let (owner, _) = match super::provider_dispatch::OwnerTurn::early(
            shared, &provider, channel_id, session.tmux.as_deref(),
            session.key.as_deref(), owner,
            (session.expired, intake_runtime_transition.guard()),
        ).await {
            Ok(owner) => owner,
            Err(()) => {
                return Ok(IntakeExecution::Executed);
            }
        };

        #[cfg(unix)]
        let owner = owner.map(|mut owner| {
            if session.expired {
                owner.guard_expired_start();
            }
            owner
        });

        let cancel_token = Arc::new(CancelToken::for_input(created_at));
        cancel_token.native_stop.first_key().arm();
        let claim_stage = crate::logging::intake_stage::Span::start(user_msg_id.get(), "claim");
        let started = intake_runtime_transition
            .complete_mailbox_claim(try_start_intake_turn(
                shared,
                channel_id,
                cancel_token.clone(),
                request_owner,
                user_msg_id,
                &mut session,
                owner.as_ref().map(|owner| owner.front().clone()),
            ))
            .await;
        claim_stage.finish(if started { "claimed" } else { "not_claimed" });
        if session.expired {
            session.mark_expired();
        }
        // #3813 Phase 1a: intake latency span anchor (turn claimed; observation-only
        // — see latency_spans.rs). Never `.log()`'d on the early returns below.
        let mut intake_latency = super::latency_spans::IntakeLatencySpans::turn_claimed();

        claim_bootstrap::bootstrap_claimed_turn(
            http,
            shared,
            started,
            channel_id,
            user_msg_id,
        )
        .await;

        // A refused claim owns no start attempt; publish only its durable queue view.
        if !started {
            super::super::intake_dispatch::hand_back_race_lost(
                _queued_drain && owner.is_none(), &mut pending_uploads, None,
            )?;
            return race_loss::handle_race_loss_enqueue(
                http,
                shared,
                token,
                &provider,
                channel_id,
                request_owner,
                user_msg_id,
                user_text,
                &reply_context,
                has_reply_boundary,
                merge_consecutive,
                &pending_uploads,
                preserve_on_cancel,
                verified_single_human_origin,
                race_loss::QueuedIntakeCause::RaceLoss,
                route,
            )
            .await.map(|_| IntakeExecution::Executed);
        }
        Box::pin(async move {
        let _turn_start_attempt = if add_turn_pending {
            tv_start_current_with_attempt(shared, http, channel_id, user_msg_id, "intake_start")
                .await
                .attempt()
        } else {
            None
        };

        placeholder_handoff::refresh_bound_busy_notice(
            http,
            shared,
            &provider,
            channel_id,
            busy_followup_retry_user_msg_id,
        )
        .await;
        #[cfg(unix)]
        let recorded_candidate =
            agy_recorded::candidate(shared, &provider, (channel_id, user_msg_id));
        #[cfg(unix)]
        let recorded_selected = recorded_candidate.is_some();
        #[cfg(not(unix))]
        let recorded_selected = false;
        let prepared_prompt = retry_prompt::prepare(shared, &provider, channel_id, retry_prompt_context).await;
        crate::services::discord::increment_global_active(shared, "intake_after_mailbox_slot");
        let owned = owner.is_some();
        let mut turn = ExecutionContext::new(
            provider.clone(),
            channel_id.get(),
            request_owner.get(),
            user_msg_id.get(),
            user_text.to_string(),
        );
        turn.intake_outbox_id = intake_outbox_id;
        let _ = super::super::intake_dispatch::QUEUED_START_ORIGINS
            .try_with(|origins| turn.input_origin_ids.extend(origins.iter().cloned()));
        turn.input_origin_ids
            .extend(crate::services::discord::decision_drain::approved_origin(user_text));
        turn.source_message_ids = source_message_ids.into_iter().map(MessageId::get).collect();
        turn.busy_followup_retry_user_msg_id = busy_followup_retry_user_msg_id.get();
        turn.followup_reply_context = prepared_prompt.context.encode();
        turn.followup_has_reply_boundary = has_reply_boundary;
        turn.followup_merge_consecutive = merge_consecutive;
        turn.followup_pending_uploads = pending_uploads.clone();
        turn.followup_preserve_on_cancel = preserve_on_cancel;
        let context = PromptContext {
            trigger: None,
            reply: prepared_prompt.rendered,
            thread_starter: !has_reply_boundary,
            profiles: PromptProfiles::for_intake(session.dispatch, user_msg_id, verified_human_origin),
        };
        let mut start = TurnStart {
            http,
            cache,
            shared,
            token,
            provider: &provider,
            channel: channel_id,
            author: (request_owner, request_owner_name),
            text: user_text,
            role: role_binding.as_ref(),
            memory_scope: memory_scope_channel_id,
            parent: final_thread_parent.as_ref(),
            allowed_tools,
            uploads: &pending_uploads,
            session,
            cancel: cancel_token.clone(),
            owner,
            #[cfg(unix)]
            recorded: recorded_candidate,
            headless: false,
            compact: false,
        };
        let clear_view = async |reason| {
            crate::services::discord::turn_view_reconciler::note_intake_turn_cleared_current_if_attempt_matches(
                shared, http, channel_id, user_msg_id, _turn_start_attempt, reason,
            ).await;
        };
        let prepared = match start.prepare(context, turn, Some(&mut intake_latency)).await {
            Ok(prepared) => prepared,
            Err(refused) => {
                use crate::services::discord::mailbox_finish::{release_unstarted_turn, unwind_unstarted_turn};
                if _queued_drain && !owned {
                    release_unstarted_turn(shared, channel_id, &cancel_token).await;
                } else {
                    unwind_unstarted_turn(shared, channel_id, &cancel_token).await;
                }
                clear_view("attachment_prepare_failed").await;
                return Err(match refused {
                    Unprepared::Uploads(error) => error.into(),
                    Unprepared::NoConversation => "agy has no conversation to compact".into(),
                });
            }
        };
        if let Err(stopped) = replay_start::check(shared, &provider, &prepared.turn, &cancel_token, &mut start.owner).await {
            if recorded_selected {
                clear_view("replay_start").await;
            }
            return stopped;
        }
        let running = match start.launch(prepared, wait_for_completion).await {
            Ok(running) => running,
            #[cfg(unix)]
            Err(refused) => {
                let SetupRefused { turn, elapsed, error, owner } = refused;
                let deferred = match owner {
                    Some(owner) => {
                        replay_start::settle_owner_setup(
                            http, shared, &turn, &cancel_token, owner, error,
                        ).await;
                        Ok(IntakeExecution::Deferred)
                    }
                    None => replay_start::defer_unsettled_setup(
                        http, shared, &turn, &cancel_token, elapsed, error,
                    ).await,
                };
                if recorded_selected {
                    clear_view("agy_recorded_preflight").await;
                }
                return deferred;
            }
            #[cfg(not(unix))]
            Err(refused) => match refused {},
        };
        intake_latency.mark_input_written();
        intake_latency.log(channel_id.get(), provider.as_str(), "submitted");
        match running {
            #[cfg(unix)]
            Running::Recorded(turn) => {
                Ok(agy_recorded::Start::intake(wait_for_completion, |entry| turn.run(entry)).await?)
            }
            Running::Streaming(completion) => {
                if wait_for_completion {
                    completion.await.map_err(|error| error.to_string())??;
                }
                Ok(IntakeExecution::Executed)
            }
        }
        }).await
    })
    .await
}

pub(super) struct Selection {
    pub path: String,
    pub session_id: Option<String>,
    pub memento_context_loaded: bool,
    pub reason: &'static str,
    pub generation: Option<u64>,
    pub channel_name: Option<String>,
    pub tmux: Option<String>,
    pub key: Option<String>,
    pub dispatch: DispatchProfile,
    pub fast_mode_channel: ChannelId,
    pub cleared: bool,
    pub expired: bool,
    pub prep_started: std::time::Instant,
}

impl Selection {
    pub(super) async fn settle(
        (http, shared, provider): (&Arc<serenity::Http>, &Arc<SharedData>, &ProviderKind),
        (channel, parent): (ChannelId, Option<&(ChannelId, Option<String>)>),
        (mut session_id, mut memento_context_loaded, mut path): (Option<String>, bool, String),
        mut reason: &'static str,
        pending_reset: Option<ResetStart<'_>>,
    ) -> Self {
        let channel_name = session_channel_name(shared, channel).await;
        let isolation = ensure_provider_worktree_isolation(
            shared,
            channel,
            &mut path,
            provider,
            channel_name.as_deref(),
        )
        .await;
        reset_provider_session_after_worktree_isolation(
            shared,
            channel,
            provider,
            isolation,
            &mut session_id,
            &mut memento_context_loaded,
            &mut reason,
        )
        .await;
        let channel_name = session_channel_name(shared, channel).await;
        let dispatch = settings::resolve_dispatch_profile(&settings::SettingsChannel::under(
            channel,
            channel_name.as_deref(),
            parent,
        ))
        .unwrap_or(DispatchProfile::Full);
        let fast_mode_channel = feature_key(shared, channel, parent).await;
        if pending_reset.is_some() {
            reset_provider_session_if_pending(
                http,
                shared,
                provider,
                channel,
                fast_mode_channel,
                pending_reset,
            )
            .await;
        }
        let mut selection = Self {
            path,
            session_id,
            memento_context_loaded,
            reason,
            generation: None,
            channel_name: None,
            tmux: None,
            key: None,
            dispatch,
            fast_mode_channel,
            cleared: false,
            expired: false,
            prep_started: std::time::Instant::now(),
        };
        selection.refresh(shared, channel).await;
        selection.channel_name = session_channel_name(shared, channel)
            .await
            .or_else(|| adk_session::registered_channel_fallback_name(channel, provider));
        if provider.supports_tui_hosting()
            && let Some(name) = selection.channel_name.as_deref()
        {
            let preferred = adk_session::build_namespaced_session_key(
                &shared.token_hash,
                provider,
                &provider.build_tmux_session_name(name),
            );
            selection.tmux =
                session_locator::channel_key(shared, provider, channel.get(), preferred)
                    .await
                    .as_deref()
                    .and_then(session_identity::tmux_name_from_session_key);
        }
        selection.key = adk_session::turn_session_key(shared, channel, provider).await;
        selection
    }

    pub(super) async fn refresh(&mut self, shared: &SharedData, channel: ChannelId) {
        let mut data = shared.core.lock().await;
        let Some(session) = data.sessions.get_mut(&channel) else {
            self.generation = None;
            return;
        };
        self.generation = Some(session.selector_generation);
        let path = session_runtime::validated_path(session, channel);
        if self.session_id.is_some() && session.session_id.is_none() {
            self.session_id = None;
            self.memento_context_loaded = session.memento_context_loaded;
            self.reason = "explicit_provider_reset";
        } else if let Some(path) = path
            && (session.session_id != self.session_id
                || session.memento_context_loaded != self.memento_context_loaded
                || path != self.path)
        {
            self.path = path;
            self.session_id = session.session_id.clone();
            self.memento_context_loaded = session.memento_context_loaded;
            self.reason = "runtime_session_rebound";
        }
    }

    pub(super) fn mark_expired(&mut self) {
        self.session_id = None;
        self.memento_context_loaded = false;
        self.reason = previous_provider_session::EXPIRED;
    }

    pub(super) async fn resume(
        &mut self,
        (shared, provider, channel): (&Arc<SharedData>, &ProviderKind, ChannelId),
        transition: &tokio::sync::OwnedMutexGuard<()>,
        claimed: Option<&Arc<CancelToken>>,
        queued: Option<(MessageId, &[MessageId])>,
    ) -> Result<(), &'static str> {
        let mut restore = super::input_payload::SessionRestore {
            selector_generation: self.generation,
            session_id: &mut self.session_id,
            memento_context_loaded: &mut self.memento_context_loaded,
            reason: &mut self.reason,
            cleared: self.cleared,
            session_key: self.key.as_deref(),
            tmux: self.tmux.as_deref(),
        };
        if claimed.is_some() {
            session_preparation::restore_cached(shared, provider, channel, &mut restore).await;
        } else {
            super::input_payload::restore_session(shared, provider, channel, restore).await;
        }
        if !self.cleared {
            let target = ExpiryTarget {
                mode: ExecutionMode::for_request(provider, channel.get(), self.tmux.as_deref()),
                cwd: &self.path,
                key: self.key.as_deref(),
                logical: self.tmux.as_deref(),
                transition,
                current: claimed,
                queued,
            };
            let selected = (
                &mut self.session_id,
                &mut self.memento_context_loaded,
                &mut self.reason,
            );
            let expire = previous_provider_session::expire_before_resume;
            self.expired = Box::pin(expire(shared, provider, channel, target, selected)).await?;
        }
        if !self.expired {
            let selected = unverified_thread_resume::Selected {
                session_id: &mut self.session_id,
                memento_context_loaded: &mut self.memento_context_loaded,
                reason: &mut self.reason,
            };
            let target = (self.tmux.as_deref(), self.key.as_deref());
            unverified_thread_resume::apply(shared, provider, channel, target, selected).await;
        }
        Ok(())
    }
}

async fn session_channel_name(shared: &SharedData, channel: ChannelId) -> Option<String> {
    let data = shared.core.lock().await;
    let session = data.sessions.get(&channel)?;
    session.channel_name.clone()
}

pub(super) struct TurnStart<'a> {
    pub http: &'a Arc<serenity::Http>,
    pub cache: Option<&'a Arc<serenity::cache::Cache>>,
    pub shared: &'a Arc<SharedData>,
    pub token: &'a str,
    pub provider: &'a ProviderKind,
    pub channel: ChannelId,
    pub author: (UserId, &'a str),
    pub text: &'a str,
    pub role: Option<&'a settings::RoleBinding>,
    pub memory_scope: ChannelId,
    pub parent: Option<&'a (ChannelId, Option<String>)>,
    pub allowed_tools: Vec<String>,
    pub uploads: &'a [Upload],
    pub session: Selection,
    pub cancel: Arc<CancelToken>,
    pub owner: Option<OwnerTurn>,
    #[cfg(unix)]
    pub recorded: Option<agy_recorded::Candidate>,
    pub headless: bool,
    pub compact: bool,
}

pub(super) struct PromptContext {
    pub trigger: Option<String>,
    pub reply: Option<String>,
    pub thread_starter: bool,
    pub profiles: PromptProfiles,
}

pub(super) struct Prepared {
    pub turn: ExecutionContext,
    prompt: String,
    system: String,
    uploads: materialize::MaterializedUploads,
    model: Option<String>,
    effort: Option<String>,
    strategy: (Option<String>, &'static str, Option<usize>),
}

pub(super) enum Unprepared {
    Uploads(String),
    NoConversation,
}

pub(super) enum Running {
    #[cfg(unix)]
    Recorded(Box<RecordedTurn>),
    Streaming(tokio::task::JoinHandle<Result<(), String>>),
}

#[cfg(unix)]
pub(super) struct SetupRefused {
    pub turn: ExecutionContext,
    pub elapsed: std::time::Duration,
    pub error: SetupError,
    pub owner: Option<OwnerTurn>,
}
#[cfg(not(unix))]
pub(super) enum SetupRefused {}

#[cfg(unix)]
pub(super) struct RecordedTurn {
    channel: ChannelId,
    handoff: agy_recorded::Handoff,
    owner: Option<OwnerTurn>,
    uploads: materialize::MaterializedUploads,
    shared: Arc<SharedData>,
}

#[cfg(unix)]
impl RecordedTurn {
    pub(super) async fn run(
        self,
        entry: agy_recorded::Start,
    ) -> Result<IntakeExecution, HeadlessTurnStartError> {
        let _uploads = self.uploads;
        let result = Box::pin(self.handoff.run(self.shared, entry, self.owner)).await;
        if let Err(error) = &result {
            tracing::warn!(channel_id = self.channel.get(), %error, "agy recorded turn did not settle");
        }
        result
    }
}

impl TurnStart<'_> {
    pub(super) async fn prepare(
        &mut self,
        context: PromptContext,
        mut turn: ExecutionContext,
        latency: Option<&mut latency_spans::IntakeLatencySpans>,
    ) -> Result<Prepared, Unprepared> {
        let Self {
            shared,
            provider,
            channel,
            role,
            ..
        } = *self;
        let session = &self.session;
        let pool = shared.pg_pool.as_ref();
        let message = MessageId::new(turn.user_msg_id);
        let turn_id = crate::db::turns::discord_turn_id(channel.get(), message.get());
        log_session_strategy_diagnostic(
            channel,
            provider,
            session.dispatch,
            session.reason,
            session.session_id.as_deref(),
            session.key.as_deref(),
            session.tmux.as_deref(),
            session.memento_context_loaded,
        )
        .await;
        let memory = settings::memory_settings_for_binding(role);
        let injection =
            build_memory_injection_plan(provider, session.session_id.is_some(), session.dispatch);
        #[cfg(unix)]
        let agy_resume = match self.recorded.as_mut() {
            Some(candidate) if !session.expired && !session.cleared => {
                candidate
                    .prompt_selector(shared, session.key.as_deref())
                    .await
            }
            _ => None,
        };
        #[cfg(not(unix))]
        let agy_resume: Option<String> = None;
        if self.compact && agy_resume.is_none() {
            return Err(Unprepared::NoConversation);
        }
        let starter = match self.parent {
            Some((parent, _))
                if context.thread_starter
                    && session.session_id.is_none()
                    && agy_resume.is_none() =>
            {
                super::super::intake_gate::thread_starter_context(
                    self.http, *parent, channel, message,
                )
                .await
            }
            _ => None,
        };
        let reply = match (context.reply, starter) {
            (Some(reply), Some(starter)) => Some(format!("{reply}\n\n{starter}")),
            (reply, starter) => reply.or(starter),
        };
        let restarts = self
            .owner
            .as_ref()
            .is_some_and(|owner| owner.restart_operation().is_some());
        let codex_fallback = *provider == ProviderKind::Codex
            && (session.session_id.is_some() || restarts)
            && !session.expired
            && !session.cleared;
        let recent = if self.compact {
            None
        } else {
            load_channel_recent_context(
                pool,
                channel,
                agy_resume.as_deref().or(session.session_id.as_deref()),
                session.expired,
                session.cleared,
                false,
                session.dispatch,
                codex_fallback || agy_resume.is_some(),
            )
            .await
        };
        let strategy = turn_context::panel_strategy(
            session.session_id.clone(),
            session.reason,
            recent.as_ref(),
        );
        let uploads = super::input_payload::prepare_uploads(self.uploads, pool)
            .await
            .map_err(Unprepared::Uploads)?;
        let (prompt, system) = if self.compact {
            ("/compact".to_owned(), String::new())
        } else {
            let prompt = TurnContext {
                uploads: &uploads.records,
                trigger: context.trigger,
                reply: reply.as_deref(),
                recent: recent.as_ref(),
                knowledge: injection.shared_knowledge_for_context.as_deref(),
                author_name: self.author.1,
                author_id: self.author.0,
                user_input: crate::services::discord::decision_drain::turn_input(self.text),
            }
            .build();
            let discord_context = {
                let data = shared.core.lock().await;
                let live = data.sessions.get(&channel);
                build_system_discord_context(
                    live.and_then(|s| s.channel_name.as_deref()),
                    live.and_then(|s| s.category_name.as_deref()),
                    provider,
                    false,
                )
            };
            let sak = injection.sak_for_system_prompt();
            let system = build_system_prompt_with_manifest(
                discord_context,
                &shared.channel_roster(channel, self.author.0, self.author.1),
                &session.path,
                channel,
                self.memory_scope,
                self.token,
                role,
                context
                    .profiles
                    .in_thread(pool, self.parent.map(|_| channel))
                    .await,
                sak,
                None,
                Some(&memory),
                crate::services::mcp_config::provider_has_memento_mcp(provider),
                matches!(provider, ProviderKind::Claude),
                recent.as_ref(),
                Some(&turn_id),
            )
            .with_session_anchors(crate::services::memory::SessionAnchorRequest {
                settings: &memory,
                provider,
                current_path: &session.path,
                channel_id: channel.get(),
                memory_scope_channel_id: self.memory_scope.get(),
                role_id: role.map(|binding| binding.role_id.as_str()),
                session_id: session.session_id.as_deref(),
                fresh: session.expired || session.cleared,
            })
            .await
            .for_launch(
                (shared, provider, channel, &turn_id),
                Some((&self.cancel, sak)),
                recent,
            );
            (prompt, system)
        };
        if let Some(latency) = latency {
            latency.mark_prep_done();
        }
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] [prompt-prep] headless={} channel={} provider={} dispatch={} memory_backend={} reused_session={} duration_ms={}",
            self.headless,
            channel.get(),
            provider.as_str(),
            dispatch_profile_label(session.dispatch),
            memory.backend.as_str(),
            session.session_id.is_some(),
            session.prep_started.elapsed().as_millis()
        );
        crate::services::observability::metrics::record_session_entry(
            channel.get(),
            provider.as_str(),
            session.session_id.is_some(),
        );
        let launch = turn_launch_settings(shared, channel, role).await;
        let (model, effort) = launch.model_and_effort(provider).await;
        let name = session.channel_name.as_deref();
        #[cfg(unix)]
        let recorded = self.recorded.is_some();
        #[cfg(not(unix))]
        let recorded = false;
        post_adk_session_status_for_channel(
            shared,
            channel,
            session.key.as_deref(),
            name,
            model.as_deref(),
            provider,
            &derive_adk_session_info(Some(self.text), name, Some(&session.path)),
            &session.path,
            if recorded { "idle" } else { "working" },
            name.and_then(adk_session::parse_thread_channel_id_from_name)
                .or_else(|| {
                    self.parent
                        .filter(|_| !self.headless)
                        .map(|_| channel.get())
                }),
            role,
        )
        .await;
        turn.turn_nonce = self.cancel.turn_nonce().map(str::to_owned);
        #[cfg(unix)]
        {
            use crate::services::discord::turn_finalizer::terminal_handler::native_supply::native_completion;
            turn.agent_id =
                native_completion::turn_role(pool, channel, name, session.key.as_deref())
                    .await
                    .agent_id;
        }
        turn.channel_name = session.channel_name.clone();
        turn.session_id = session.session_id.clone();
        turn.session_key = session.key.clone();
        turn.tmux_session_name = session.tmux.clone().filter(|name| {
            prelaunch_runtime_kind(provider, channel.get(), Some(name.as_str())).is_some()
        });
        turn.worktree_path = {
            let data = shared.core.lock().await;
            data.sessions
                .get(&channel)
                .and_then(|session| session.worktree.as_ref())
                .map(|worktree| worktree.worktree_path.clone())
        };
        turn_context::fill_thread(&mut turn, self.http, self.cache, self.parent).await;
        Ok(Prepared {
            turn,
            prompt,
            system,
            uploads,
            model,
            effort,
            strategy,
        })
    }

    pub(super) async fn launch(
        self,
        prepared: Prepared,
        wait_for_completion: bool,
    ) -> Result<Running, SetupRefused> {
        let Self {
            http,
            shared,
            provider,
            channel,
            session,
            cancel,
            owner,
            allowed_tools,
            ..
        } = self;
        let Prepared {
            mut turn,
            prompt,
            system,
            uploads,
            model,
            effort,
            strategy,
        } = prepared;
        let pool = shared.pg_pool.as_ref();
        let key = session.key.as_deref();
        let tmux = session.tmux.as_deref();
        agy_claim::stamp_http(&mut turn);
        let execution = provider_isolation::execution_context(
            provider,
            self.role,
            channel.get(),
            session.key.clone(),
            session.tmux.clone(),
            session.channel_name.clone(),
        );
        let mode = ExecutionMode::for_request(provider, channel.get(), tmux);
        let existing =
            || crate::services::turn_host::for_key(pool, provider, channel.get(), key, mode);
        #[cfg(not(unix))]
        let host: TurnHost = existing().await;
        #[cfg(unix)]
        let (recorded, host): (_, TurnHost) = if *provider == ProviderKind::Antigravity {
            let attempted = std::time::Instant::now();
            let handoff = match self.recorded {
                Some(candidate) => {
                    candidate.stamp_target(&mut turn);
                    let input = agy_recorded::Input {
                        prompt: &prompt,
                        system: &system,
                        model: model.as_deref(),
                        effort: effort.as_deref(),
                        cwd: &session.path,
                        allowed_tools: &allowed_tools,
                        cancel: &cancel,
                        context: &execution,
                    };
                    candidate.prepare(http, shared, &turn, input).await
                }
                None => Err("agy recorded writer is not ready".into()),
            };
            match handoff {
                Ok((handoff, host)) => (Some(handoff), host),
                Err(error) => {
                    tracing::warn!(channel_id = channel.get(), %error, "agy recorded handoff refused before start");
                    return Err(SetupRefused {
                        turn,
                        elapsed: attempted.elapsed(),
                        error,
                        owner,
                    });
                }
            }
        } else {
            (None, existing().await)
        };
        #[cfg(unix)]
        let announces = !(self.headless && recorded.is_some());
        #[cfg(not(unix))]
        let announces = true;
        let turn_id = crate::db::turns::discord_turn_id(channel.get(), turn.user_msg_id);
        emit_planned_session_strategy(
            shared,
            channel,
            &turn_id,
            key,
            ((&strategy, &cancel), &host, provider, tmux),
        )
        .await;
        if announces {
            let nonce = turn.turn_nonce.as_deref();
            adk_session::record_turn_start_origin(shared, key, provider, channel, nonce).await;
            crate::logging::intake_stage::mark(turn.user_msg_id, "turn_start", None);
            typing_indicator::start_launched_turn(shared, http.clone(), provider, &turn, &host);
        }
        #[cfg(unix)]
        if let Some(handoff) = recorded {
            return Ok(Running::Recorded(Box::new(RecordedTurn {
                channel,
                handoff,
                owner,
                uploads,
                shared: shared.clone(),
            })));
        }
        let fast_mode = native_fast_mode_override_for_turn(
            provider,
            channel_fast_mode_setting(shared, session.fast_mode_channel).await,
        );
        let compact_token_limit =
            adk_session::codex_compact_token_limit(pool, provider, model.as_deref()).await;
        let timing = crate::logging::intake_timing::carry();
        #[cfg(unix)]
        let native_context = turn.stored();
        let writer = writer_turn::WriterTurn::new(owner.is_some(), session.generation);
        let (tx, rx) = mpsc::channel();
        let (producer_shared, provider, producer_cancel) =
            (shared.clone(), provider.clone(), cancel.clone());
        let producer = tokio::task::spawn_blocking(move || {
            let _uploads = uploads;
            let _timing = timing.entered();
            let capture = session_prompt::Scope::enter(&producer_cancel);
            let pool = producer_shared.pg_pool.as_ref();
            let key = session.key.as_deref();
            let run = || {
                if session.expired
                    && owner.is_none()
                    && !provider_dispatch::cold_dispatch_is_current(
                        &host,
                        pool,
                        &provider,
                        channel.get(),
                        key,
                    )
                {
                    return Err("NotSent(\"expired_session_host_changed\")".into());
                }
                let turn = provider_dispatch::StreamingTurn {
                    #[cfg(unix)]
                    native_context: Some(native_context),
                    pool,
                    shared: Some(&producer_shared),
                    provider: &provider,
                    prompt: &prompt,
                    session_id: session.session_id.as_deref(),
                    working_dir: &session.path,
                    system_prompt: Some(&system),
                    allowed_tools: &allowed_tools,
                    cancel: producer_cancel.clone(),
                    tmux_session_name: session.tmux.as_deref(),
                    session_key: key,
                    host: &host,
                    channel_id: channel.get(),
                    model: model.as_deref(),
                    native_fast_mode: fast_mode,
                    effort: effort.as_deref(),
                    compact_token_limit,
                    force_fresh: session.expired,
                };
                provider_dispatch::execute(turn, tx.clone(), owner)
            };
            let result =
                crate::services::platform::with_provider_execution_context(execution, || {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
                });
            let succeeded = matches!(&result, Ok(Ok(())));
            match result {
                Ok(Ok(())) => capture.success(),
                Ok(Err(error)) => {
                    tracing::warn!("  [streaming] Error: {error}");
                    let _ = tx.send(provider_dispatch::producer_error(error));
                }
                Err(info) => drop(tx.send(producer_panic("streaming", info))),
            }
            succeeded
        });
        Ok(Running::Streaming(writer.finish(
            shared.clone(),
            cancel,
            turn,
            rx,
            producer,
            wait_for_completion,
        )))
    }
}
