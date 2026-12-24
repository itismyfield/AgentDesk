use super::super::super::queue_marker;
use super::super::super::turn_view_reconciler::note_intake_turn_started_current_with_attempt as tv_start_current_with_attempt;
use super::provider_dispatch::producer_panic;
use super::*;
use crate::services::provider::session_prompt;

mod adk_thread;
#[cfg(unix)]
use super::agy_recorded;
mod claim_bootstrap;
mod host_refusal;
mod placeholder_handoff;
pub(super) mod race_loss;
pub(super) mod replay_start;
mod retry_prompt;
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
            reply_to_user_message,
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
        let admitted = host_refusal::admitted_owner_uploads(http, shared, &settings_provider, inbound, owner.as_ref(), input);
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

                            // Check worktree: always use worktree for thread sessions,
                            // or when conflict detected with another session on same path.
                            // Use both dispatch_thread_parents (for reused threads) AND Discord API
                            // thread detection (for first-turn in newly created threads where
                            // dispatch_thread_parents hasn't been populated yet).
                            let (wt_info, provider_isolation_applied) = {
                                let is_thread =
                                    shared.dispatch.thread_parents.contains_key(&channel_id)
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

        let route = adk_thread::resolve(shared, channel_id, queued);
        let final_thread_parent = super::super::super::resolve_thread_parent(http, channel_id).await;
        let Some(resolved_role_binding) = adk_thread::turn_binding(
            deps, route, final_thread_parent.as_ref(),
            (&mut pending_uploads, taken),
        ).await else {
            return pre_admission_control::handled_locally(owner).await;
        };
        let Some(intake_runtime_transition) = runtime_transition::acquire_after_redirect_or_requeue(
            (http, shared, token, &provider),
            channel_id,
            (turn_kind, request_owner, user_msg_id, user_text),
            (&reply_context, has_reply_boundary, merge_consecutive),
            &mut pending_uploads,
            (
                reply_to_user_message,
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
        let (mut session_id, mut memento_context_loaded, mut current_path) =
            intake_runtime_transition.state.clone();
        let mut session_strategy_reason = if session_id.is_some() {
            "runtime_cached_provider_session"
        } else if auto_start_provider_isolated {
            "provider_channel_worktree_isolated"
        } else {
            "no_runtime_provider_session"
        };

        // Sanitize input
        let sanitized_input = crate::services::discord::decision_drain::turn_input(user_text);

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

        {
            let channel_name_for_isolation = {
                let data = shared.core.lock().await;
                data.sessions
                    .get(&channel_id)
                    .and_then(|session| session.channel_name.clone())
            };
            let isolation_outcome = ensure_provider_worktree_isolation(
                shared,
                channel_id,
                &mut current_path,
                &provider,
                channel_name_for_isolation.as_deref(),
            )
            .await;
            reset_provider_session_after_worktree_isolation(
                shared,
                channel_id,
                &provider,
                isolation_outcome,
                &mut session_id,
                &mut memento_context_loaded,
                &mut session_strategy_reason,
            )
            .await;
        }

        let dispatch_profile = {
            let data = shared.core.lock().await;
            let channel_name = data
                .sessions
                .get(&channel_id)
                .and_then(|session| session.channel_name.as_deref());
            settings::resolve_dispatch_profile(channel_id, channel_name).unwrap_or(DispatchProfile::Full)
        };

        let fast_mode_channel_id =
            feature_key(shared, channel_id, final_thread_parent.as_ref()).await;
        super::super::super::commands::reset_provider_session_if_pending(
            http,
            shared,
            &provider,
            channel_id,
            fast_mode_channel_id,
            Some((intake_runtime_transition.guard(), None)),
        )
        .await;
        let prompt_prep_started = std::time::Instant::now();

        let state = (
            current_path,
            session_id,
            memento_context_loaded,
            session_strategy_reason,
        );
        let runtime = resolve_channel_runtime_for_launch(shared, &provider, channel_id, state).await;
        current_path = runtime.0;
        session_id = runtime.1;
        memento_context_loaded = runtime.2;
        session_strategy_reason = runtime.3;
        let (channel_name, tmux_session_name, mut selector_generation) = (runtime.4, runtime.5, runtime.6);
        let adk_session_key = super::super::super::adk_session::turn_session_key;
        let adk_session_key = adk_session_key(shared, channel_id, &provider).await;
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
        let session_was_cleared = taken_cleared;
        super::input_payload::restore_session(
            shared, &provider, channel_id,
            super::input_payload::SessionRestore {
                selector_generation,
                session_id: &mut session_id,
                memento_context_loaded: &mut memento_context_loaded,
                reason: &mut session_strategy_reason,
                cleared: session_was_cleared,
                session_key: adk_session_key.as_deref(),
                tmux: tmux_session_name.as_deref(),
            },
        ).await;
        use crate::services::discord::previous_provider_session;
        let expired_provider_session = if !session_was_cleared {
            let expires = Box::pin(previous_provider_session::expire_before_resume(
                shared, &provider, channel_id,
                previous_provider_session::ExpiryTarget {
                    mode: crate::services::turn_host::ExecutionMode::for_request(&provider, channel_id.get(), tmux_session_name.as_deref()),
                    cwd: &current_path,
                    key: adk_session_key.as_deref(),
                    logical: tmux_session_name.as_deref(),
                    transition: intake_runtime_transition.guard(),
                    current: None,
                    queued: (_queued_drain && owner.is_none())
                        .then_some((user_msg_id, source_message_ids.as_slice())),
                },
                (&mut session_id, &mut memento_context_loaded, &mut session_strategy_reason),
            )).await;
            match expires {
                Ok(expired) => expired,
                Err(reason) => {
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
                    super::super::intake_dispatch::hand_back_race_lost(_queued_drain, &mut pending_uploads)?;
                    return race_loss::handle_race_loss_enqueue(
                        http, shared, token, &provider, channel_id, channel_id,
                        turn_kind, request_owner, user_msg_id, user_text, &reply_context,
                        has_reply_boundary, merge_consecutive, &pending_uploads, reply_to_user_message,
                        preserve_on_cancel, verified_single_human_origin, race_loss::QueuedIntakeCause::ExpiryDeferred,
                        route,
                    ).await.map(|_| IntakeExecution::Executed);
                }
            }
        } else {
            false
        };
        if !expired_provider_session {
            super::unverified_thread_resume::apply(
                shared, &provider, channel_id,
                (tmux_session_name.as_deref(), adk_session_key.as_deref()),
                super::unverified_thread_resume::Selected {
                    session_id: &mut session_id,
                    memento_context_loaded: &mut memento_context_loaded,
                    reason: &mut session_strategy_reason,
                },
            ).await;
        }
        #[cfg(unix)]
        let (owner, _) = match super::provider_dispatch::OwnerTurn::early(
            shared, &provider, channel_id, tmux_session_name.as_deref(),
            adk_session_key.as_deref(), owner,
            (expired_provider_session, intake_runtime_transition.guard()),
        ).await {
            Ok(owner) => owner,
            Err(()) => {
                return Ok(IntakeExecution::Executed);
            }
        };

        #[cfg(unix)]
        let owner = owner.map(|mut owner| {
            if expired_provider_session {
                owner.guard_expired_start();
            }
            owner
        });

        let turn_id = format!("discord:{}:{}", channel_id.get(), user_msg_id.get());

        // #1332: probe turn liveness BEFORE posting any placeholder so a queued
        // message renders the dedicated `📬 메시지 대기 중` card instead of the
        // misleading `🔄 백그라운드 처리 중` Active card. The previous order
        // (send_intake_placeholder → mailbox_try_start_turn) made every queued
        // message look like processing had already begun.
        //
        // Create cancel token — with second check to close the TOCTOU race window.
        // Multiple messages can pass the initial cancel_tokens check (line 169) concurrently
        // because the async gap between check and insert allows interleaving.
        // If another message won the race, queue ourselves and clean up.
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
                (adk_session_key.as_deref(), &provider, LaunchState {
                    path: &mut current_path,
                    session_id: &mut session_id,
                    loaded: &mut memento_context_loaded,
                    reason: &mut session_strategy_reason,
                    selector_generation: &mut selector_generation,
                }),
                owner.as_ref().map(|owner| owner.front().clone()),
            ))
            .await;
        claim_stage.finish(if started { "claimed" } else { "not_claimed" });
        if expired_provider_session {
            session_id = None;
            memento_context_loaded = false;
            session_strategy_reason = previous_provider_session::EXPIRED;
        }
        // The claim owns the route: publish it before this turn can be observed.
        if started {
            adk_thread::publish(&route, shared, &provider);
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

        let queued_placeholder_handoff = if started {
            shared
                .remove_queued_placeholder(channel_id, user_msg_id)
                .await
        } else {
            None
        };

        if queued_placeholder_handoff.is_some() && !turn_kind.is_background_trigger() {
            for emoji in crate::services::discord::queue_reactions::QUEUE_PENDING_REACTION_EMOJIS {
                queue_marker::note_removed_current(
                    shared,
                    http,
                    channel_id,
                    user_msg_id,
                    emoji,
                    "dequeue_head_queue_marker_clear",
                )
                .await;
            }
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] 📭 DEQUEUE: cleared queue-pending reaction(s) on promoted message (channel {}, msg {})",
                channel_id,
                user_msg_id
            );
        }

        // A refused claim owns no start attempt; publish only its durable queue view.
        if !started {
            super::super::intake_dispatch::hand_back_race_lost(
                _queued_drain && owner.is_none(), &mut pending_uploads,
            )?;
            return race_loss::handle_race_loss_enqueue(
                http,
                shared,
                token,
                &provider,
                channel_id,
                channel_id,
                turn_kind,
                request_owner,
                user_msg_id,
                user_text,
                &reply_context,
                has_reply_boundary,
                merge_consecutive,
                &pending_uploads,
                reply_to_user_message,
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
            queued_placeholder_handoff,
        )
        .await;
        #[cfg(unix)]
        let mut recorded_candidate = owner.is_none().then(|| {
            agy_recorded::candidate(shared, &provider, (channel_id, user_msg_id))
        }).flatten();
        #[cfg(unix)]
        let recorded_selected = recorded_candidate.is_some();
        #[cfg(not(unix))]
        let recorded_selected = false;
        if let Some(existing) = queued_placeholder_handoff {
            let disposition =
                queued_card_gate::release_or_rekey(shared, channel_id, existing, &[user_msg_id])
                    .await;
            if let QueuedCardDisposition::Released(teardown) = disposition {
                let _ = queued_card_gate::teardown_delete(http, shared, teardown).await;
            }
        }
        let prepared_prompt = retry_prompt::prepare(shared, &provider, channel_id, retry_prompt_context).await;
        let reply_context = prepared_prompt.rendered.clone();

        crate::services::discord::increment_global_active(shared, "intake_after_mailbox_slot");
        let claim_started = std::time::Instant::now();
        shared.turn_start_times.insert(channel_id, claim_started);
        log_session_strategy_diagnostic(
            channel_id,
            &provider,
            dispatch_profile,
            session_strategy_reason,
            session_id.as_deref(),
            adk_session_key.as_deref(),
            tmux_session_name.as_deref(),
            memento_context_loaded,
        )
        .await;
        // General recall stays model-owned; session anchors use the native instruction layer.
        let memory_settings = settings::memory_settings_for_binding(role_binding.as_ref());
        // Prepend pending file uploads
        let memory_injection_plan =
            build_memory_injection_plan(&provider, session_id.is_some(), dispatch_profile);
        #[cfg(unix)]
        let agy_resume = match recorded_candidate.as_mut() {
            Some(candidate)
                if !expired_provider_session && !session_was_cleared =>
            {
                candidate.prompt_selector(shared, adk_session_key.as_deref()).await
            }
            _ => None,
        };
        #[cfg(not(unix))]
        let agy_resume: Option<String> = None;
        let codex_fallback = provider == ProviderKind::Codex && session_id.is_some();
        let channel_recent_context = load_channel_recent_context(
            shared.pg_pool.as_ref(),
            channel_id,
            agy_resume.as_deref().or(session_id.as_deref()),
            expired_provider_session,
            session_was_cleared,
            // #4658: intake (live user) turns are never scheduled-snapshot turns.
            false,
            dispatch_profile,
            None,
            codex_fallback || agy_resume.is_some(),
        )
        .await;
        let selected_strategy = super::turn_context::panel_strategy(
            session_id.clone(), session_strategy_reason,
            channel_recent_context.as_ref(),
        );
        let materialized_uploads = match super::input_payload::prepare_uploads(&pending_uploads, shared.pg_pool.as_ref()).await {
            Ok(uploads) => uploads,
            Err(error) => {
                if crate::services::discord::mailbox_finish::unwind_unstarted_turn(shared, channel_id, &cancel_token).await {
                    shared.turn_start_times.remove_if(&channel_id, |_, at| *at == claim_started);
                }
                crate::services::discord::turn_view_reconciler::note_intake_turn_cleared_current_if_attempt_matches(
                    shared, http, channel_id, user_msg_id, _turn_start_attempt, "attachment_prepare_failed",
                ).await;
                return Err(error.into());
            }
        };
        let context_prompt = TurnContext {
            provider: &provider,
            session_id: session_id.as_deref(),
            uploads: &materialized_uploads.records,
            trigger: None,
            reply: reply_context.as_deref(),
            recent: channel_recent_context.as_ref(),
            knowledge: memory_injection_plan
                .shared_knowledge_for_context
                .as_deref(),
            author_name: request_owner_name,
            author_id: request_owner,
            user_input: sanitized_input,
        }
        .build();
        // Build Discord context info
        let discord_context = {
            let data = shared.core.lock().await;
            let session = data.sessions.get(&channel_id);
            build_system_discord_context(
                session.and_then(|s| s.channel_name.as_deref()),
                session.and_then(|s| s.category_name.as_deref()),
                &provider,
                false,
                final_thread_parent.is_some(),
            )
        };
        // Claude keeps SAK in the system prompt for prefix-cache stability.
        // Non-Claude providers receive SAK in the user context instead.
        let sak_for_system = memory_injection_plan.sak_for_system_prompt();
        let built_system_prompt = build_system_prompt_with_manifest(
            discord_context,
            &shared.channel_roster(channel_id, request_owner, request_owner_name),
            &current_path,
            channel_id,
            memory_scope_channel_id,
            token,
            role_binding.as_ref(),
            PromptProfiles::for_intake(dispatch_profile, user_msg_id, verified_human_origin)
                .in_thread(shared.pg_pool.as_ref(), final_thread_parent.as_ref().map(|_| channel_id))
                .await,
            sak_for_system,
            None,
            Some(&memory_settings),
            crate::services::mcp_config::provider_has_memento_mcp(&provider),
            matches!(&provider, ProviderKind::Claude),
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
                role_id: role_binding.as_ref().map(|binding| binding.role_id.as_str()),
                session_id: session_id.as_deref(),
                fresh: expired_provider_session || session_was_cleared,
            })
            .await;
        let system_prompt_owned = built_system_prompt.for_launch(
            (shared, &provider, channel_id, &turn_id), Some((&cancel_token, sak_for_system)), channel_recent_context,
        );
        let prompt_prep_duration_ms = prompt_prep_started.elapsed().as_millis();
        // #3813 Phase 1a: prompt prep complete — this mark sits INSIDE the
        // `[prompt-prep]` window below (overlaps it; do not sum — see latency_spans.rs).
        intake_latency.mark_prep_done();
        let provider_label = provider.as_str();
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] [prompt-prep] channel={} provider={} dispatch={} memory_backend={} reused_session={} duration_ms={}",
            channel_id.get(),
            provider_label,
            dispatch_profile_label(dispatch_profile),
            memory_settings.backend.as_str(),
            session_id.is_some(),
            prompt_prep_duration_ms
        );
        // #1085: track provider-session reuse rate so we can monitor whether the
        // idle-timeout extension and reset removals are actually translating into
        // reused sessions (vs. falling back to fresh sessions every turn).
        crate::services::observability::metrics::record_session_entry(
            channel_id.get(),
            provider_label,
            session_id.is_some(),
        );
        let prelaunch_runtime_kind =
            prelaunch_runtime_kind(&provider, channel_id.get(), tmux_session_name.as_deref());

        let launch = super::super::super::commands::turn_launch_settings(
            shared, channel_id, channel_id, role_binding.as_ref(),
        ).await;
        let (model_for_turn, effort_for_turn) = launch.model_and_effort(&provider).await;
        let adk_session_name = channel_name.clone();
        let adk_session_info = derive_adk_session_info(
            Some(user_text),
            channel_name.as_deref(),
            Some(&current_path),
        );
        let adk_thread_channel_id =
            adk_thread::resolve_channel_id(adk_session_name.as_deref(), shared, channel_id);
        post_adk_session_status_for_channel(
            shared,
            channel_id,
            adk_session_key.as_deref(),
            adk_session_name.as_deref(),
            model_for_turn.as_deref(),
            &provider,
            &adk_session_info,
            &current_path,
            if recorded_selected { "idle" } else { "working" },
            adk_thread_channel_id,
            role_binding.as_ref(),
        )
        .await;

        let (logical_channel_id, thread_id, thread_title) =
            if let Some((parent_id, _parent_name)) = final_thread_parent.as_ref() {
                let title = resolve_channel_category(http, cache, channel_id);
                let (live_thread_title, _) = session_runtime::scope_intake_reads(false, title).await;
                (parent_id.get(), Some(channel_id.get()), live_thread_title)
            } else {
                (channel_id.get(), None, None)
            };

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
        turn.turn_nonce = cancel_token.turn_nonce().map(str::to_owned);
        turn.channel_name = channel_name.clone();
        turn.session_id = session_id.clone();
        turn.tmux_session_name = tmux_session_name
            .clone()
            .filter(|_| prelaunch_runtime_kind.is_some());
        turn.worktree_path = {
            let data = shared.core.lock().await;
            data.sessions
                .get(&channel_id)
                .and_then(|session| session.worktree.as_ref())
                .map(|worktree| worktree.worktree_path.clone())
        };
        turn.followup_reply_context = prepared_prompt.context.encode();
        turn.followup_has_reply_boundary = has_reply_boundary;
        turn.followup_merge_consecutive = merge_consecutive;
        turn.followup_pending_uploads = pending_uploads.clone();
        turn.followup_preserve_on_cancel = preserve_on_cancel;
        turn.logical_channel_id = Some(logical_channel_id);
        turn.thread_id = thread_id;
        turn.thread_title = thread_title;
        turn.session_key = adk_session_key.clone();
        let discard_refused = async |reason| {
            if recorded_selected {
                crate::services::discord::turn_view_reconciler::note_intake_turn_cleared_current_if_attempt_matches(
                    shared, http, channel_id, user_msg_id, _turn_start_attempt, reason,
                ).await;
            }
        };
        if let Err(stopped) = replay_start::check(shared, &provider, &turn, &cancel_token).await {
            discard_refused("replay_start").await;
            return stopped;
        }
        super::agy_claim::stamp_http(&mut turn);
        let provider_execution_context = super::provider_isolation::execution_context(&provider, role_binding.as_ref(), channel_id.get(), adk_session_key.clone(), tmux_session_name.clone(), channel_name.clone());
        let mode = crate::services::turn_host::ExecutionMode::for_request(&provider, channel_id.get(), tmux_session_name.as_deref());
        let existing_host = || crate::services::turn_host::for_key(
            shared.pg_pool.as_ref(), &provider, channel_id.get(), adk_session_key.as_deref(), mode,
        );
        #[cfg(not(unix))]
        let turn_host = existing_host().await;
        #[cfg(unix)]
        let (recorded, turn_host) = if provider == ProviderKind::Antigravity {
            let attempted = std::time::Instant::now();
            let prepared = match recorded_candidate {
                Some(candidate) => {
                    candidate.stamp_target(&mut turn);
                    let input = agy_recorded::Input {
                        prompt: &context_prompt, system: &system_prompt_owned, model: model_for_turn.as_deref(),
                        cwd: &current_path, allowed_tools: &allowed_tools, cancel: &cancel_token,
                        context: &provider_execution_context,
                    };
                    candidate.prepare(http, shared, &turn, input).await
                }
                None => Err("agy recorded writer is not ready".into()),
            };
            match prepared {
                Ok((handoff, host)) => (Some(handoff), host),
                Err(error) => {
                    tracing::warn!(channel_id=channel_id.get(), %error, "agy recorded handoff refused before start");
                    let deferred = replay_start::defer_unsettled_setup(http,shared,&turn,&cancel_token,attempted.elapsed(),error).await;
                    discard_refused("agy_recorded_preflight").await;
                    return deferred;
                }
            }
        } else {
            (None, existing_host().await)
        };
        emit_planned_session_strategy(
            shared,
            channel_id,
            &turn_id,
            adk_session_key.as_deref(),
            None,
            ((&selected_strategy, &cancel_token), &turn_host, &provider, tmux_session_name.as_deref()),
        )
        .await;
        super::super::super::adk_session::record_turn_start_origin(
            shared, turn.session_key.as_deref(), &provider, channel_id, turn.turn_nonce.as_deref(),
        )
        .await;
        // Create channel for streaming
        let (tx, rx) = mpsc::channel();
        let session_id_clone = session_id.clone();
        let current_path_clone = current_path.clone();
        let cancel_token_clone = cancel_token.clone();
        // Auto-sync worktree before sending message to session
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
                    Err(e) => tracing::warn!("  [{ts}] ⚠ worktree-autosync: failed to run — {e}"),
                }
            }
        }

        let native_fast_mode_override = native_fast_mode_override_for_turn(
            &provider,
            super::super::super::commands::channel_fast_mode_setting(shared, fast_mode_channel_id)
                .await,
        );

        let compact_token_limit_for_codex =
            super::super::super::adk_session::codex_compact_token_limit(
                shared.pg_pool.as_ref(),
                &provider,
                model_for_turn.as_deref(),
            )
            .await;
        // Run the provider in a blocking thread
        let provider_for_blocking = provider.clone();
        let execution_pool = shared.pg_pool.clone();
        let turn_shared = shared.clone();
        let execution_key = adk_session_key.clone();
        let timing = crate::logging::intake_timing::carry();
        crate::logging::intake_stage::mark(user_msg_id.get(), "turn_start", None);
        super::typing_indicator::start_launched_turn(shared, http.clone(), &provider, &turn, &turn_host);
        #[cfg(unix)]
        if let Some(recorded) = recorded {
            intake_latency.mark_input_written();
            intake_latency.log(channel_id.get(), provider_label, "submitted");
            let shared = shared.clone();
            return Ok(agy_recorded::Start::intake(wait_for_completion, move |entry| async move {
                let materialized_uploads = materialized_uploads;
                let result = Box::pin(recorded.run(shared, entry)).await;
                drop(materialized_uploads);
                if let Err(error) = &result {
                    tracing::warn!(channel_id=channel_id.get(), %error, "agy recorded turn did not settle");
                }
                result
            }).await?);
        }
        #[cfg(unix)]
        let native_context = turn.stored();
        let writer = super::writer_turn::WriterTurn::new(owner.is_some(), selector_generation);
        let producer = tokio::task::spawn_blocking(move || {
            let _upload_lifetime = materialized_uploads;
            let _timing = timing.entered();
            let prompt_capture = session_prompt::Scope::enter(&cancel_token_clone);
            let result = crate::services::platform::with_provider_execution_context(
                provider_execution_context,
                || {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        if expired_provider_session && owner.is_none()
                            && !super::provider_dispatch::cold_dispatch_is_current(&turn_host, execution_pool.as_ref(), &provider_for_blocking, channel_id.get(), execution_key.as_deref())
                        {
                            return Err("NotSent(\"expired_session_host_changed\")".into());
                        }
                        super::provider_dispatch::execute(
                            super::provider_dispatch::StreamingTurn {
                                #[cfg(unix)]
                                native_context: Some(native_context),
                                pool: execution_pool.as_ref(),
                                shared: Some(&turn_shared),
                                provider: &provider_for_blocking,
                                prompt: &context_prompt,
                                session_id: session_id_clone.as_deref(),
                                working_dir: &current_path_clone,
                                system_prompt: Some(&system_prompt_owned),
                                allowed_tools: &allowed_tools,
                                cancel: cancel_token_clone,
                                tmux_session_name: tmux_session_name.as_deref(),
                                session_key: execution_key.as_deref(),
                                host: &turn_host,
                                channel_id: channel_id.get(),
                                model: model_for_turn.as_deref(),
                                native_fast_mode: native_fast_mode_override,
                                effort: effort_for_turn.as_deref(),
                                compact_token_limit: compact_token_limit_for_codex,
                                force_fresh: expired_provider_session,
                            },
                            tx.clone(),
                            owner,
                        )
                    }))
                },
            );

            let succeeded = matches!(&result, Ok(Ok(())));
            match result {
                Ok(Ok(())) => prompt_capture.success(),
                Ok(Err(e)) => {
                    tracing::warn!("  [streaming] Error: {}", e);
                    let _ = tx.send(super::provider_dispatch::producer_error(e));
                }
                Err(info) => drop(tx.send(producer_panic("streaming", info))),
            }
            succeeded
        });

        intake_latency.mark_input_written();
        intake_latency.log(channel_id.get(), provider_label, "submitted");
        let completion = writer.finish(shared.clone(), cancel_token.clone(), turn, rx, producer, wait_for_completion);
        if wait_for_completion {
            completion.await.map_err(|error| error.to_string())??;
        }
        Ok(IntakeExecution::Executed)
        }).await
    })
    .await
}
