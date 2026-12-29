use super::super::super::turn_view_reconciler::note_intake_turn_started_current_with_attempt as tv_start_current_with_attempt;
use super::provider_dispatch::producer_panic;
use super::*;
use crate::db::projects::runs::{ThreadSession, thread_session};
use crate::domain::outbound::intent::direct_intent;
use crate::services::cluster::attachment_transfer::{materialize, uploads::Upload};
use crate::services::discord::mailbox_finish::release_unstarted_turn;
use crate::services::discord::previous_provider_session::{self, ExpiryTarget};
use crate::services::discord::{
    adk_session, e2e_channels, model_catalog, session_identity, session_locator,
};
use crate::services::provider::session_prompt;
use crate::services::session_host::surface_policy::uses_relay;
use crate::services::turn_host::{ExecutionMode, TurnHost};
use crate::services::turn_orchestrator::ResetStart;

mod adk_thread;
use super::agy_recorded;
pub mod claim_bootstrap;
mod host_refusal;
pub mod race_loss;
pub mod replay_start;
pub mod retry_prompt;
use crate::services::discord::agy_delivery::recovery_ports::RecordedPort;
use replay_start::SetupError;
pub mod session_preparation;
pub(super) mod worker_entry;

pub use crate::services::cluster::intake_turn::IntakeRequest;
pub use crate::services::discord::queue_io::transport::IntakeDeps;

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
    Box::pin(async move {
        let _queued_drain = queued_at.is_some();
        let created_at = queued_at.unwrap_or_else(std::time::Instant::now);
        let restore_deadline = crate::utils::bridge_deadline::current();
        let (io, cache, shared, token) = (&deps.io, deps.cache.as_ref(), deps.shared, deps.token);
        let IntakeRequest {
            intake_outbox_id,
            channel_id,
            user_msg_id,
            source_message_ids,
            request_owner,
            request_owner_name: request_owner_name_owned,
            user_text: user_text_owned,
            reply_to_user_message: _,
            defer_watcher_resume: _,
            wait_for_completion,
            merge_consecutive: _,
            reply_context,
            has_reply_boundary,
            dm_hint,
            turn_kind,
            prompt_origin,
            preserve_on_cancel: _,
        } = request;
        let verified_human_origin = prompt_origin.verified_human() && !turn_kind.is_background_trigger();
        let retry_prompt_context = retry_prompt::ingress(reply_context, _queued_drain, durable_reply_context);
        let request_owner_name = request_owner_name_owned.as_str();
        let user_text = user_text_owned.as_str();
        use crate::services::discord::shared_state::channel::ReadMode;
        let channel_lookup = (io.read)(channel_id, ReadMode::Timed("intake_turn_channel")).await.ok()
            .map(|channel| channel.checked(channel_id));
        if super::super::super::resolve_is_dm_channel(
            dm_hint,
            matches!(channel_lookup, Some(Ok(None))),
        ) {
            return pre_admission_control::handled_locally(owner).await;
        }
        if let Some(channel) = channel_lookup.as_ref() {
            let _ = crate::services::tui_o::cutover::record_discord_channel_read(channel_id.get(), channel.clone());
        }
        shared.record_channel_speaker(channel_id, request_owner, request_owner_name, false);
        let (settings_provider, allowed_tools) = {
            let settings = shared.settings.read().await;
            (settings.provider.clone(), settings.allowed_tools.clone())
        };
        let early_channel_name = shared
            .core
            .lock()
            .await
            .sessions
            .get(&channel_id)
            .and_then(|session| session.channel_name.clone());
        let early_thread_parent = super::super::super::resolve_thread_parent(io, channel_id).await;
        let agy_ready = {
            let early_resolved_channel_name = if early_channel_name.is_none() {
                let (channel_name, _) = resolve_channel_category(io, cache, channel_id).await;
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
        let inbound = (channel_id, channel_id);
        let input = (preloaded_uploads, agy_ready);
        let channel = channel_lookup.as_ref().and_then(|read| read.as_ref().ok()?.as_ref());
        let admitted = host_refusal::admitted_owner_uploads(shared, (&settings_provider, channel), inbound, owner.as_ref(), input);
        let Some(preloaded_uploads) = admitted.await? else {
            return Ok(IntakeExecution::Executed);
        };
        if owner.is_none() && matches!(
            pre_admission_control::route(&settings_provider, !preloaded_uploads.is_empty(), user_text),
            pre_admission_control::PreAdmissionRoute::Continue
        ) {
            return Err("input owner unavailable".into());
        }
        let context = (shared.pg_pool.as_ref(), &settings_provider);
        let project = Selection::project(context, channel_id, early_thread_parent.as_ref()).await?;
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
                    let ch_name = {
                        let data = shared.core.lock().await;
                        data.sessions
                            .get(&channel_id)
                            .and_then(|s| s.channel_name.clone())
                    };
                    let mut workspace = project.as_ref().and_then(|p| p.cwd.clone())
                        .or_else(|| settings::resolve_workspace(channel_id, ch_name.as_deref()));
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
                    if let Some(ws_path) = workspace.as_ref().filter(|path| std::path::Path::new(path).is_dir()) {
                        let ws = std::path::Path::new(ws_path);
                        {
                            let canonical = ws
                                .canonicalize()
                                .map(|p| p.display().to_string())
                                .unwrap_or_else(|_| ws_path.clone());
                            let (ch_name_api, cat_name) =
                                resolve_channel_category(io, cache, channel_id).await;
                            let ch_name = match super::super::super::resolve_thread_parent(
                                io, channel_id,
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
                                    || super::super::super::resolve_thread_parent(io, channel_id)
                                        .await
                                        .is_some();
                                let data = shared.core.lock().await;
                                let conflict =
                                    detect_worktree_conflict(&data.sessions, &canonical, channel_id);
                                drop(data);
                                let provider_isolation_required =
                                    super::super::super::agentdesk_config::resolve_worktree_isolation_policy(
                                        channel_id,
                                        ch_name.as_deref(),
                                    ).unwrap_or_default();
                                let needs_worktree =
                                    is_thread || conflict.is_some() || provider_isolation_required;
                                let mut fresh_worktree = false;
                                let wt_info = if needs_worktree && project.as_ref().is_none_or(|p| p.cwd.is_none()) {
                                    let reason = if is_thread {
                                        "thread session"
                                    } else if provider_isolation_required {
                                        "provider isolation"
                                    } else {
                                        "conflict"
                                    };
                                    let ch = ch_name.as_deref().unwrap_or("unknown");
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
                        let notice = super::super::super::session_runtime::missing_workspace_notice(workspace.as_deref());
                        let mut notice = direct_intent(channel_id, &notice, true);
                        notice.nonce = Some(format!("ws-{user_msg_id}"));
                        shared.deliver(notice).await?;
                        return pre_admission_control::handled_locally(owner).await;
                    }
                }
            };
        let add_turn_pending = !super::super::super::is_internal_message_id(user_msg_id);

        let route = queued.unwrap_or(adk_thread::Route { target: channel_id, parent: None, role: None });
        let final_thread_parent = super::super::super::resolve_thread_parent(io, channel_id).await;
        let resolved_role_binding = match adk_thread::turn_binding(
            deps, (channel_id, route), final_thread_parent.as_ref(),
            (&mut pending_uploads, taken),
        ).await {
            Ok(binding) => binding,
            Err(adk_thread::Mismatch::RejectFront) => {
                return pre_admission_control::handled_locally(owner).await;
            }
            Err(adk_thread::Mismatch::KeepFront(reason)) => {
                if let Some(owner) = owner {
                    owner.hold_before_submit(&reason).await;
                    return Ok(IntakeExecution::Executed);
                }
                return Err(reason.into());
            }
        };
        let transition = try_intake_runtime_transition_after_redirect(
            shared, channel_id, (session_id, memento_context_loaded, current_path),
        ).await;
        let intake_runtime_transition = match transition {
            Ok(transition) => transition,
            Err(_) => {
                race_loss::restore_uploads(shared, channel_id, &mut pending_uploads, taken, owner.is_some()).await?;
                if let Some(owner) = owner {
                    owner.hold_before_submit("intake_session_transition_busy").await;
                    crate::services::discord::queue_io::kick_after_transition(
                        shared, &provider, channel_id, channel_id, "intake_session_transition_busy",
                    );
                    return Ok(IntakeExecution::Deferred);
                }
                return Err("intake_session_transition_busy".into());
            }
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

        let provider = if route.role.is_some() || e2e_channels::is_e2e_channel(channel_id) {
            role_binding
                .as_ref()
                .and_then(|rb| rb.provider.clone())
                .unwrap_or(provider)
        } else {
            provider
        };

        let mut session = Selection::settle(
            (io, shared, &provider),
            (channel_id, final_thread_parent.as_ref()),
            project,
            intake_runtime_transition.state.clone(),
            reason,
            Some((intake_runtime_transition.guard(), None)),
        )
        .await;
        let pre_admission_control::PreAdmission::Continue =
            pre_admission_control::resolve(
                (shared, &provider, !pending_uploads.is_empty()),
                (channel_id, user_msg_id),
                user_text,
            )
            .await
        else {
            return pre_admission_control::handled_locally(owner).await;
        };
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
        let taken = Some((taken_upload_count, taken_cleared));
        if owner.is_none() {
            race_loss::restore_uploads(shared, channel_id, &mut pending_uploads, taken, false).await?;
            return Err("input owner unavailable".into());
        }
        let resumed = session
            .resume((shared, &provider, channel_id), intake_runtime_transition.guard(), None)
            .await;
        if let Err(reason) = resumed {
            race_loss::restore_uploads(shared, channel_id, &mut pending_uploads, taken, true).await?;
            drop(intake_runtime_transition);
            if let Some(owner) = owner {
                owner.hold_before_submit(reason).await;
                return Ok(IntakeExecution::Deferred);
            }
            return Err(reason.into());
        }
        #[cfg(unix)]
        let owner = match super::provider_dispatch::OwnerTurn::early(
            shared, &provider, channel_id, session.tmux.as_deref(),
            session.key.as_deref(), owner,
            (session.expired, intake_runtime_transition.guard()),
        ).await {
            Ok(owner) => owner,
            Err(()) => {
                race_loss::restore_uploads(shared, channel_id, &mut pending_uploads, taken, true).await?;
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
                owner.as_ref().map(|owner| owner.claim().front().clone()),
            ))
            .await;
        claim_stage.finish(if started { "claimed" } else { "not_claimed" });
        if session.expired {
            session.mark_expired();
        }
        let mut intake_latency = super::latency_spans::IntakeLatencySpans::turn_claimed();

        let delete_recap = io.delete_recap.clone();
        claim_bootstrap::bootstrap_claimed_turn(
            shared,
            started,
            channel_id,
            user_msg_id,
            move |channel, message| delete_recap(channel, message),
        )
        .await;

        if !started {
            race_loss::restore_uploads(shared, channel_id, &mut pending_uploads, taken, owner.is_some()).await?;
            if let Some(owner) = owner {
                owner.hold_before_submit("turn_claim_lost").await;
                return Ok(IntakeExecution::Deferred);
            }
            return Err("input owner claim unavailable".into());
        }
        Box::pin(async move {
        let _turn_start_attempt = if add_turn_pending {
            tv_start_current_with_attempt(shared, channel_id, user_msg_id, "intake_start")
                .await
                .attempt()
        } else {
            None
        };

        #[cfg(all(any(test, feature = "test-support"), unix))]
        if super::super::intake_dispatch::boot_probe::dispatched(channel_id.get(), user_msg_id.get(), owner.is_some()) {
            return pre_admission_control::handled_locally(owner).await;
        }
        let recorded_candidate =
            agy_recorded::candidate(shared, &provider, (channel_id, user_msg_id));
        let recorded_selected = recorded_candidate.is_some();
        let prepared_prompt = retry_prompt::prepare(shared, &provider, channel_id, retry_prompt_context).await;
        crate::services::discord::increment_global_active(shared, "intake_after_mailbox_slot");
        let mut turn = ExecutionContext::new(
            provider.clone(),
            channel_id.get(),
            request_owner.get(),
            user_msg_id.get(),
            user_text.to_string(),
        );
        turn.intake_outbox_id = intake_outbox_id;
        turn.input_origin_ids
            .extend(crate::services::discord::decision_drain::approved_origin(user_text));
        turn.source_message_ids = source_message_ids.into_iter().map(MessageId::get).collect();
        turn.followup_reply_context = prepared_prompt.context.encode();
        let context = PromptContext {
            trigger: None,
            reply: prepared_prompt.rendered,
            thread_starter: !has_reply_boundary,
            profiles: PromptProfiles::for_intake(session.dispatch, user_msg_id, verified_human_origin),
        };
        let mut start = TurnStart {
            io,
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
            recorded: recorded_candidate,
            headless: false,
            compact: false,
            opening: false,
        };
        let clear_view = async |reason| {
            crate::services::discord::turn_view_reconciler::note_intake_turn_cleared_current_if_attempt_matches(
                shared, channel_id, user_msg_id, _turn_start_attempt, reason,
            ).await;
        };
        let prepared = match start.prepare(context, turn, Some(&mut intake_latency)).await {
            Ok(prepared) => prepared,
            Err(refused) => {
                release_unstarted_turn(shared, channel_id, &cancel_token).await;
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
        let verified_alarm_input = verified_human_origin.then_some((channel_id.get(), user_msg_id.get()));
        let running = match start.launch(prepared, wait_for_completion, verified_alarm_input).await {
            Ok(running) => running,
            Err(refused) => {
                let SetupRefused { turn, error, owner } = refused;
                let deferred = match owner {
                    Some(owner) => {
                        replay_start::settle_owner_setup(
                            &io.replay, shared, &turn, &cancel_token, owner, error,
                        ).await;
                        Ok(IntakeExecution::Deferred)
                    }
                    None => replay_start::stop_unowned_setup(&io.replay, shared, &turn, &cancel_token, error).await,
                };
                if recorded_selected {
                    clear_view("agy_recorded_preflight").await;
                }
                return deferred;
            }
        };
        intake_latency.mark_input_written();
        intake_latency.log(channel_id.get(), provider.as_str(), "submitted");
        match running {
            Running::Recorded(turn) => {
                Ok(agy_recorded::Start::intake(wait_for_completion, |entry| turn.run(entry)).await?)
            }
            Running::Opened => Ok(IntakeExecution::Executed),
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

pub struct Selection {
    project: Option<ThreadSession>,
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
    pub(super) async fn project(
        (pool, provider): (Option<&sqlx::PgPool>, &ProviderKind),
        channel: ChannelId,
        parent: Option<&(ChannelId, Option<String>)>,
    ) -> anyhow::Result<Option<ThreadSession>> {
        let (Some(pool), Some((id, _))) = (pool, parent) else {
            return Ok(None);
        };
        let binding = resolve_thread_role_binding(channel, None, parent).role_binding;
        let agent = binding.as_ref().map_or("", |b| b.role_id.as_str());
        let who = (agent, provider.as_str());
        let project = thread_session(pool, (channel.get(), id.get()), who).await?;
        if let Some(stage) = &project {
            let local = crate::services::platform::SELF_INSTANCE_ID.get();
            anyhow::ensure!(
                stage.node_id == crate::services::project_engine::agent::THREADS
                    || local == Some(&stage.node_id),
                "project thread belongs to another node"
            );
        }
        Ok(project)
    }

    pub async fn settle(
        (io, shared, provider): (&TurnIo, &Arc<SharedData>, &ProviderKind),
        (channel, parent): (ChannelId, Option<&(ChannelId, Option<String>)>),
        project: Option<ThreadSession>,
        (mut session_id, mut memento_context_loaded, mut path): (Option<String>, bool, String),
        mut reason: &'static str,
        pending_reset: Option<ResetStart<'_>>,
    ) -> Self {
        let channel_name = session_channel_name(shared, channel).await;
        let isolation = if let Some(cwd) = project.as_ref().and_then(|p| p.cwd.as_ref()) {
            let mut core = shared.core.lock().await;
            let session = core.session_entry(channel);
            path.clone_from(cwd);
            session.current_path = Some(path.clone());
            session.worktree = None;
            Default::default()
        } else {
            let name = channel_name.as_deref();
            ensure_provider_worktree_isolation(shared, channel, &mut path, provider, name).await
        };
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
        if let Some(start) = pending_reset {
            use crate::services::discord::commands::control::reset_provider_session_if_pending;
            let _ = reset_provider_session_if_pending(
                io.clone(),
                shared,
                provider,
                channel,
                fast_mode_channel,
                Some(start),
            )
            .await;
        }
        let mut selection = Self {
            project,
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

    pub async fn resume(
        &mut self,
        (shared, provider, channel): (&Arc<SharedData>, &ProviderKind, ChannelId),
        transition: &tokio::sync::OwnedMutexGuard<()>,
        claimed: Option<&Arc<CancelToken>>,
    ) -> Result<(), &'static str> {
        if let Some(name) = self.channel_name.as_deref() {
            let preferred = adk_session::build_namespaced_session_key(
                &shared.token_hash,
                provider,
                &provider.build_tmux_session_name(name),
            );
            let key = session_locator::register_channel_key(
                shared.pg_pool.as_ref(),
                &shared.token_hash,
                provider,
                channel.get(),
                preferred,
            )
            .await?;
            if provider.supports_tui_hosting() {
                self.tmux = session_identity::tmux_name_from_session_key(&key);
            }
            self.key = Some(key);
        }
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
    pub io: &'a TurnIo,
    pub cache: Option<&'a ChannelCache>,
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
    pub recorded: Option<agy_recorded::Candidate>,
    pub headless: bool,
    pub compact: bool,
    pub opening: bool,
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
    Recorded(Box<RecordedTurn>),
    Opened,
    Streaming(tokio::task::JoinHandle<Result<(), String>>),
}

pub(super) struct SetupRefused {
    pub turn: ExecutionContext,
    pub error: SetupError,
    pub owner: Option<OwnerTurn>,
}
pub(super) struct RecordedTurn {
    channel: ChannelId,
    handoff: agy_recorded::Handoff<RecordedPort>,
    owner: Option<OwnerTurn>,
    uploads: materialize::MaterializedUploads,
    shared: Arc<SharedData>,
}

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
        let agy_resume = match self.recorded.as_mut() {
            Some(candidate) if !session.expired && !session.cleared => {
                let known = session.session_id.is_some();
                candidate
                    .prompt_selector(shared, session.key.as_deref(), known)
                    .await
            }
            _ => None,
        };
        if self.compact && agy_resume.is_none() {
            return Err(Unprepared::NoConversation);
        }
        let starter = match self.parent {
            Some((parent, _))
                if context.thread_starter
                    && session.session_id.is_none()
                    && agy_resume.is_none() =>
            {
                (shared.runtime_ports.thread_starter)(&shared.http, (*parent, channel, message))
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
        let recent = if self.compact || self.opening {
            None
        } else if crate::domain::human_input::is_real_discord_message_id_value(message.get())
            && !session.expired
            && let Some(history) =
                crate::services::discord::prompt_builder::ChannelRecentContextManifestInput::unread(
                    pool,
                    provider.as_str(),
                    shared
                        .http
                        .cached_serenity_ctx
                        .get()
                        .map(|ctx| ctx.http.as_ref()),
                    channel,
                    agy_resume.as_deref().or(session.session_id.as_deref()),
                    message.get(),
                    &turn.source_message_ids,
                )
                .await
                .map_err(|e| {
                    Unprepared::Uploads(format!("이전 글 조회 실패로 입력을 보류했습니다. {e}"))
                })?
        {
            Some(history)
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
        let recent_from_channel = recent.as_ref().is_some_and(|r| {
            r.audit_reason.starts_with("channel_history") && !r.rendered_context.is_empty()
        });
        let strategy = turn_context::panel_strategy(
            session.session_id.clone(),
            session.reason,
            recent.as_ref(),
        );
        let uploads = super::input_payload::prepare_uploads(self.uploads, pool)
            .await
            .map_err(Unprepared::Uploads)?;
        let (mut prompt, system) = if self.compact {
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
                crate::services::discord::prompt_builder::ChannelContext::new(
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
        if recent_from_channel
            && (system.len() + prompt.len() + 8192) as u64 > provider.default_context_window()
        {
            return Err(Unprepared::Uploads(
                "이전 글과 현재 지시를 담을 공간이 부족해 보류했습니다.".into(),
            ));
        }
        if self.opening {
            prompt.clear();
        }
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
        let launch = model_catalog::launch::turn_launch_settings(shared, channel, role).await;
        let defaults = launch.model_and_effort(provider).await;
        let (model, effort) = match &session.project {
            Some(stage) => stage.launch_settings(defaults),
            None => defaults,
        };
        let name = session.channel_name.as_deref();
        let recorded = self.recorded.is_some();
        adk_session::TurnStatus {
            token_hash: &shared.token_hash,
            channel_id: channel,
            session_key: session.key.as_deref(),
            name,
            model: model.as_deref(),
            provider,
            session_info: Some(&derive_adk_session_info(
                Some(self.text),
                name,
                Some(&session.path),
            )),
            tokens: None,
            cwd: Some(&session.path),
            status: if recorded || self.opening {
                "idle"
            } else {
                "working"
            },
            thread_channel_id: name
                .and_then(adk_session::parse_thread_channel_id_from_name)
                .or_else(|| {
                    self.parent
                        .filter(|_| !self.headless)
                        .map(|_| channel.get())
                }),
            agent_id: role.map(|binding| binding.role_id.as_str()),
            marker: adk_session::TurnMarker::Status,
        }
        .post()
        .await;
        turn.turn_nonce = self.cancel.turn_nonce().map(str::to_owned);
        {
            use crate::services::discord::turn_finalizer::terminal_handler::writer_completion;
            turn.agent_id =
                writer_completion::turn_role(pool, channel, name, session.key.as_deref())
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
        turn_context::fill_thread(&mut turn, self.io, self.cache, self.parent).await;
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
        verified_alarm_input: Option<(u64, u64)>,
    ) -> Result<Running, SetupRefused> {
        let Self {
            io,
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
        let mut execution = provider_isolation::execution_context(
            provider,
            self.role,
            channel.get(),
            session.key.clone(),
            session.tmux.clone(),
            session.channel_name.clone(),
        );
        if let (Some(pool), Some((parent, _))) =
            (pool, self.parent.filter(|_| session.project.is_some()))
        {
            let profile = previous_provider_session::project_profile(
                pool,
                &shared.token_hash,
                provider,
                channel,
            )
            .await;
            execution.project_account = Some((parent.get(), profile));
        }
        execution.project_model_specified =
            session.project.as_ref().is_some_and(|p| p.model.is_some());
        let mode = ExecutionMode::for_request(provider, channel.get(), tmux);
        let existing =
            || crate::services::turn_host::for_key(pool, provider, channel.get(), key, mode);
        let fast_mode = native_fast_mode_override_for_turn(
            provider,
            shared
                .channel_fast_mode_setting(session.fast_mode_channel)
                .await,
        );
        let compact_token_limit =
            adk_session::codex_compact_token_limit(pool, provider, model.as_deref()).await;
        let (recorded, host): (_, TurnHost) = if self.recorded.is_some()
            || uses_relay(provider, channel.get())
        {
            let handoff = match self.recorded {
                Some(candidate) => {
                    candidate.stamp_target(&mut turn);
                    let input = agy_recorded::Input {
                        prompt: &prompt,
                        system: &system,
                        model: model.as_deref(),
                        effort: effort.as_deref(),
                        fast: fast_mode,
                        compact_token_limit,
                        cwd: &session.path,
                        allowed_tools: &allowed_tools,
                        cancel: &cancel,
                        context: &execution,
                    };
                    let connect = |scope| (io.recorded)(scope, verified_alarm_input);
                    candidate
                        .prepare((connect, io.replay.clone()), shared, &turn, input)
                        .await
                }
                None => Err("agy recorded writer is not ready".into()),
            };
            match handoff {
                Ok((handoff, host)) => (Some(handoff), host),
                Err(error) => {
                    tracing::warn!(channel_id = channel.get(), %error, "agy recorded handoff refused before start");
                    return Err(SetupRefused { turn, error, owner });
                }
            }
        } else {
            (None, existing().await)
        };
        let announces = !self.opening && !(self.headless && recorded.is_some());
        let turn_id = crate::db::turns::discord_turn_id(channel.get(), turn.user_msg_id);
        if !self.opening {
            emit_planned_session_strategy(
                shared,
                channel,
                &turn_id,
                key,
                ((&strategy, &cancel), &host, provider, tmux),
            )
            .await;
        }
        if announces {
            let nonce = turn.turn_nonce.as_deref();
            adk_session::record_turn_start_origin(shared, key, provider, channel, nonce).await;
            crate::logging::intake_stage::mark(turn.user_msg_id, "turn_start", None);
            (shared.runtime_ports.turn_typing)(shared, provider, &turn, &host);
        }
        if let Some(handoff) = recorded {
            if self.opening {
                return match handoff
                    .open(agy_recorded::AgyProjection(shared.clone()))
                    .await
                {
                    Ok(()) => Ok(Running::Opened),
                    Err(error) => Err(SetupRefused { turn, error, owner }),
                };
            }
            return Ok(Running::Recorded(Box::new(RecordedTurn {
                channel,
                handoff,
                owner,
                uploads,
                shared: shared.clone(),
            })));
        }
        let timing = crate::logging::intake_timing::carry();
        #[cfg(unix)]
        let native_context = turn.stored();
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
        if self.opening {
            if producer.await.is_ok_and(|opened| opened) {
                return Ok(Running::Opened);
            }
            let failed = rx.try_iter().find_map(|message| match message {
                crate::services::agent_protocol::StreamMessage::Error { message, .. } => {
                    Some(message)
                }
                _ => None,
            });
            return Err(SetupRefused {
                turn,
                error: SetupError::Failed(failed.unwrap_or("the screen did not open".into())),
                owner: None,
            });
        }
        Ok(Running::Streaming(writer_turn::finish(
            shared.clone(),
            cancel,
            turn,
            rx,
            producer,
            wait_for_completion,
        )))
    }
}
