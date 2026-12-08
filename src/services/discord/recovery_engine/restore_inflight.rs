//! Restart-path inflight recovery scan (#3834 decompose split).
//!
//! Behavior-preserving extraction from `recovery_engine.rs`: retry-aware tmux
//! probes, recovered-turn mailbox finalization, live output-path detection, and
//! the restart `restore_inflight_turns` scan/reattach/session-retry path. The
//! root facade re-exports the public entry points so existing external paths stay
//! stable. Moved verbatim except for module-local path qualification required by
//! the new child-module boundary.

#[cfg(any(test, feature = "test-support"))]
pub use super::idle_captured_response::{
    finish_recovered_turn_mailbox_for_captured_state, retire_captured_ready_response,
    settle_ready_without_output_for_actor,
};
use super::idle_captured_response::{
    finish_recovered_turn_mailbox_with_snapshot, settle_ready_without_output,
};

use super::{terminal_watcher::restart_report_watcher_start, *};

#[cfg(not(unix))]
fn build_tmux_death_diagnostic(_name: &str, _output_path: Option<&str>) -> Option<String> {
    None
}

use super::state_extractors::{
    recovery_output_path_with_tmux_fallback, restart_report_output_path, restore_tmux_session_name,
};

#[cfg(unix)]
use super::herdr_row_end::held_at_restore;

#[path = "restore_inflight/kickoff_identity.rs"]
pub mod kickoff_identity;
pub use kickoff_identity::finish_recovered_turn_mailbox;
#[path = "restore_inflight/output_paths.rs"]
mod output_paths;
#[cfg(unix)]
pub(super) use output_paths::detect_live_tmux_output_path;
#[path = "restore_inflight/replay_hold.rs"]
mod replay_hold;
#[path = "restore_inflight/routine_presentation.rs"]
mod routine_presentation;
#[path = "restore_inflight/runtime_kind_skip.rs"]
mod runtime_kind_skip;
pub(super) use routine_presentation::adopt_quiet_drain_restart;
pub use routine_presentation::settle_routine_no_visible;
use runtime_kind_skip::SkipReason;

#[path = "restore_inflight/replay_decision.rs"]
mod replay_decision;
use replay_decision::observe_restore_inflight_snapshot;

async fn restore_admitted_native_stop_pin(
    shared: &Arc<SharedData>,
    state: &inflight::InflightTurnState,
) {
    let snapshot = super::mailbox_snapshot(shared, ChannelId::new(state.channel_id)).await;
    if snapshot.active_user_message_id.map(|id| id.get())
        == Some(state.effective_finalizer_turn_id())
        && let Some(token) = snapshot.cancel_token
    {
        super::inflight::restore_native_stop_pin(state, &token);
    }
}

fn consume_refused_o_restart_marker(
    shared: &SharedData,
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
    readopted: bool,
) {
    if !readopted
        && super::runtime::readopt_marker_eligible_real_user(state)
        && crate::services::tui_o::cutover::boot_ownership()
            .into_iter()
            .any(|(channel, _, owner)| {
                channel == state.channel_id && owner.is_some_and(|owner| owner.peek().owned())
            })
    {
        let _ = inflight::consume_stale_restart_marker_if_identity_unchanged(
            provider,
            state,
            shared.restart.current_generation,
        );
    }
}

pub async fn restore_inflight_turns(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) {
    let states = inflight::load_inflight_states(provider);
    let (states, boot) = super::receipt_settle::settle_boot(shared, states).await;
    observe_restore_inflight_snapshot(
        provider,
        &states,
        shared.restart.recovery_started_at.elapsed(),
    );
    if states.is_empty() {
        replay_decision::spawn_pg_only(shared.pg_pool.as_ref(), provider.as_str());
        return;
    }

    Box::pin(restore_inflight_states(http, shared, provider, states)).await;
    boot.settle_cleared(shared, provider).await;
    replay_decision::spawn_pg_only(shared.pg_pool.as_ref(), provider.as_str());
}

pub async fn restore_inflight_states(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    states: Vec<inflight::InflightTurnState>,
) {
    let settings_snapshot = shared.settings.read().await.clone();

    // Reconcile wrappers preserve planned-restart rows via `PlannedRestartSkipped`; the
    // loader applies the mode-specific 1800s drain / 900s hot-swap retention checks.
    // That preservation is separate from the generation fence below. If generation
    // allocation cannot advance the positive durable epoch (flock failure, atomic-write
    // failure, or u64::MAX saturation), a prior-process row can look current and remain
    // for this process's lifetime. This intentional over-suppression prevents relay loss;
    // its bound is the next boot that successfully advances the epoch. An allocation-
    // provenance witness belongs to #5482.
    #[cfg(unix)]
    let channels: Vec<u64> = states.iter().map(|state| state.channel_id).collect();
    for mut state in states {
        if replay_hold::hold_agy_imessage(&state) {
            continue;
        }
        #[cfg(unix)]
        if super::herdr_before_start_restart::settle_receipt(http, shared, provider, &state).await {
            continue;
        }
        #[cfg(not(unix))]
        if state.herdr_before_start_stop.is_some()
            || inflight::before_start_receipt_present(provider, state.channel_id)
        {
            continue;
        }
        if settle_routine_no_visible(shared, provider, &state).await {
            continue;
        }
        // An unverified projected receipt waits for another pass without persisting a read error.
        if !replay_hold::hydrate_replay_hold(
            shared.pg_pool.as_ref(),
            &mut state,
            shared.restart.replay_restart.get(),
        )
        .await
        {
            continue;
        }
        if state.replay_rerun_blocked() {
            replay_hold::deliver_held_debt(http, shared, provider, &mut state).await;
            continue;
        }
        if matches!(
            crate::services::agent_recovery::channel_recovery_intake(
                provider,
                &state.channel_id.to_string()
            )
            .await,
            Some(crate::services::agent_recovery::RecoveryIntake::Skip)
        ) {
            continue;
        }
        // #897 round-4 High: rebind_origin inflights are synthetic
        // placeholders owned by `/api/inflight/rebind` and do NOT carry
        // a real user message, dispatch context, or placeholder Discord
        // message. Restart recovery has nothing meaningful to do with
        // them — running `replace_long_message_raw(msg_id=0)`, writing
        // `discord:<channel>:0` analytics rows, or emitting reactions
        // against `MessageId::new(0)` would all produce bogus state
        // (flagged by #897 round-4 review). The operator is expected to
        // re-invoke `/api/inflight/rebind` after dcserver comes back up
        // if the orphan tmux is still alive. Clear the stale state and
        // skip further processing for this entry.
        if state.rebind_origin {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] ⏭ recovery: skipping rebind-origin inflight for channel {} — operator must re-invoke /api/inflight/rebind post-restart",
                state.channel_id
            );
            super::inflight::clear_rebind_origin_for_reconcile(provider, &state);
            continue;
        }

        let Some(channel_id) = super::inflight::opt_channel_id(state.channel_id) else {
            tracing::warn!(
                provider = %provider.as_str(),
                "inflight recovery skipped because persisted channel id is zero"
            );
            continue;
        };
        // A policy receipt settles or stays before the marker hold; without one nothing changes.
        #[cfg(unix)]
        if let Some(r) = super::herdr_before_start_restart::decode(shared, provider, &state) {
            r.settle(http, shared, &state).await;
            continue;
        }
        // A held Herdr turn, or a restarted one its end pass reads later, skips the wrapper path.
        #[cfg(unix)]
        if held_at_restore(provider, &state) {
            tracing::info!(
                channel_id = state.channel_id,
                "recovery kept a held Herdr turn"
            );
            continue;
        }
        // An admitted Herdr terminal settles from its persisted kind, never from a transcript read.
        #[cfg(unix)]
        if let Some(terminal) = super::herdr_admitted_restart::admitted(provider, &state) {
            terminal.settle(http, shared, &state).await;
            continue;
        }

        // Skip rows whose on-disk `runtime_kind` was a
        // present-but-unknown variant string. `load_inflight_states_from_root`
        // distinguishes this from "field absent" (legacy v7 rows) via the
        // transient `runtime_kind_unknown_on_disk` flag, so the existing
        // heuristic recovery path still runs for absent-field legacy rows.
        // Also skip when a row's persisted
        // `version` is ahead of this binary and `runtime_kind` is missing —
        // forward-marked rows authored by a newer binary should not be
        // guessed at.
        let runtime_kind_skew_detected = state.runtime_kind_unknown_on_disk
            || (state.runtime_kind.is_none()
                && state.version > super::inflight::inflight_state_version());
        if runtime_kind_skew_detected {
            runtime_kind_skip::settle(shared, provider, &state, SkipReason::Unknown).await;
            super::inflight::clear_inflight_state_for_reconcile(provider, &state);
            continue;
        }
        let is_dm = matches!(
            channel_id.to_channel(http).await,
            Ok(serenity::model::channel::Channel::Private(_))
        );
        let restart_report = (shared.runtime_ports.load_restart_report)(provider, state.channel_id);
        let clear_loaded_restart_report = shared.runtime_ports.clear_loaded_restart_report;
        let restart_report_exists = restart_report.is_some();
        // #3562: derive the turn identity and agent role so the recovery_fired
        // observability events back-trace to a specific agent/turn. `turn_id`
        // matches the recovered-transcript key (joins turn_started/turn_finished
        // for message-bearing turns); `agent_id` is the role bound to the channel.
        let recovery_turn_id = super::analytics_transcript::recovered_transcript_turn_id(
            state.channel_id,
            state.user_msg_id,
            state.session_key.as_deref(),
            state.turn_start_offset,
            &state.started_at,
        );
        let recovery_agent_id =
            resolve_role_binding(channel_id, state.channel_name.as_deref()).map(|b| b.role_id);
        let recovery_reason = if restart_report_exists {
            "restart_report"
        } else {
            "restore_inflight"
        };
        crate::services::observability::emit_recovery_fired(
            provider.as_str(),
            state.channel_id,
            state.dispatch_id.as_deref(),
            state.session_key.as_deref(),
            Some(recovery_turn_id.as_str()),
            recovery_agent_id.as_deref(),
            recovery_reason,
        );
        emit_recovery_quality_event(
            provider,
            state.channel_id,
            state.dispatch_id.as_deref(),
            state.session_key.as_deref(),
            Some(recovery_turn_id.as_str()),
            recovery_agent_id.as_deref(),
            recovery_reason,
        );

        // No generation gate — adopt mode allows old-gen session recovery. If a
        // restart report exists, check whether the agent already finished before
        // skipping recovery: a completed result is delivered directly and clears
        // both the inflight state and the restart report, so the flush loop won't
        // overwrite the message with a generic follow-up.
        if restart_report_exists {
            let output_path_for_check = restart_report_output_path(provider, &state);
            let restart_tmux_name = recovery_tmux_session_name(provider, &state);
            let completed_during_downtime_end = output_path_for_check
                .as_deref()
                .and_then(|path| success_result_end_offset_after_offset(path, state.last_offset));
            let completed_during_downtime = completed_during_downtime_end.is_some();
            let completed_during_downtime_drained = match (
                output_path_for_check.as_deref(),
                completed_during_downtime_end,
            ) {
                (Some(path), Some(confirmed_end)) => {
                    terminal_success_output_drained_for_recovery(
                        path,
                        confirmed_end,
                        restart_tmux_name.as_deref(),
                    )
                    .await
                }
                (None, Some(_)) => true,
                _ => false,
            };

            if completed_during_downtime && !completed_during_downtime_drained {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::warn!(
                    "  [{ts}] ⚠ recovery: terminal success observed for channel {} but tmux output has not stayed drained; reattaching watcher",
                    state.channel_id
                );
            }

            if completed_during_downtime_drained {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] ✓ recovering completed turn for channel {} (restart report exists but output has result)",
                    state.channel_id
                );
                let (recovered_session_id, recovered_usage) = output_path_for_check
                    .as_deref()
                    .map(|path| {
                        extract_turn_analytics_from_output(
                            path,
                            state.turn_start_offset.unwrap_or(state.last_offset),
                        )
                    })
                    .unwrap_or((None, None));
                let extracted = output_path_for_check
                    .as_deref()
                    .map(|p| extract_response_from_output(p, state.last_offset))
                    .unwrap_or_default();
                let assistant_response = if extracted.trim().is_empty() {
                    state.full_response.clone()
                } else {
                    extracted
                };
                let final_text = if assistant_response.trim().is_empty() {
                    RECOVERED_WITHOUT_TEXT.to_string()
                } else {
                    super::formatting::format_for_discord_with_provider(
                        &assistant_response,
                        provider,
                    )
                };
                // An un-anchored TUI-direct/recovery turn (current_msg_id == 0)
                // delivers the recovered text as a NEW channel message, not an
                // in-place edit (the helper handles both); `relay_ok` still
                // reflects actual delivery so recovery never advances without
                // posting. `MessageId::new(0)` would panic.
                let recovery_context = RecoveryDeliveryContext::from_state(
                    shared,
                    provider,
                    &state,
                    completed_during_downtime_end
                        .map(|confirmed_end| (state.last_offset, confirmed_end)),
                    shared.restart.current_generation,
                );
                let relay_ok = relay_recovery_body_to_placeholder(
                    http,
                    shared,
                    &state,
                    channel_id,
                    optional_message_id(state.current_msg_id),
                    &final_text,
                    recovery_context.as_ref(),
                )
                .await
                .delivered();
                if !should_advance_recovery_dispatch_after_relay(relay_ok) {
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::warn!(
                        "  [{ts}] ⚠ recovery: Discord relay failed before downtime dispatch completion — preserving inflight for retry"
                    );
                    continue;
                }
                // Settle before the visible completion, which may already drop the row.
                super::analytics_transcript::settle_recovered_answer(
                    shared.pg_pool.as_ref(),
                    &state,
                    &assistant_response,
                )
                .await;
                // Mark the user message completed only after terminal delivery
                // commits (else the channel shows completion without the final
                // message). A message-less turn (user_msg_id == 0) has no analytics
                // row to key (`discord:<ch>:0` is bogus) and `MessageId::new(0)`
                // panics; the transcript persist below stays unconditional.
                let user_msg_id = optional_message_id(state.user_msg_id);
                let visible_outcome = complete_recovery_visible_turn(
                    http,
                    shared,
                    provider,
                    &state,
                    false,
                    "completed_during_downtime",
                )
                .await;
                if !visible_outcome.should_proceed() {
                    // Reserved for future non-proceeding recovery outcomes.
                    // A TUI quiescence timeout is not one: terminal delivery
                    // evidence is authoritative for mailbox/inflight cleanup.
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::warn!(
                        provider = %provider.as_str(),
                        channel_id = channel_id.get(),
                        "[{ts}] ⚠ recovery (completed_during_downtime) deferred by non-proceeding visible outcome"
                    );
                    continue;
                }
                // Complete the dispatch if this was a work dispatch turn — the
                // normal completion path was lost when dcserver restarted.
                // #142: implementation/rework need explicit completion. Review
                // and review-decision stay pending until their API handlers run.
                // Parse saved DISPATCH evidence first; reused threads may
                // already have a newer pending dispatch on the same thread.
                let recovered_dispatch_id = parse_dispatch_id(&state.user_text).or(
                    lookup_pending_dispatch_for_thread(shared.api_port, state.channel_id).await,
                );
                let role_binding = resolve_role_binding(channel_id, state.channel_name.as_deref());
                let duration_ms =
                    recovered_turn_duration_ms(Some(state.started_at.as_str())).unwrap_or(0);
                let has_completion_evidence = if shared.pg_pool.is_some() {
                    if let Some(user_msg_id) = user_msg_id {
                        super::turn_bridge::persist_turn_analytics_row_with_handles(
                            shared.pg_pool.as_ref(),
                            provider,
                            channel_id,
                            user_msg_id,
                            role_binding.as_ref(),
                            recovered_dispatch_id
                                .as_deref()
                                .or(state.dispatch_id.as_deref()),
                            state.session_key.as_deref(),
                            recovered_session_id
                                .as_deref()
                                .or(state.session_id.as_deref()),
                            &state,
                            recovered_usage.unwrap_or_default(),
                            duration_ms,
                        );
                    }
                    persist_recovered_transcript(
                        shared.pg_pool.as_ref(),
                        provider,
                        &state,
                        recovered_dispatch_id
                            .as_deref()
                            .or(state.dispatch_id.as_deref()),
                        &assistant_response,
                    )
                    .await
                } else {
                    !assistant_response.trim().is_empty()
                };
                let completion_context = has_completion_evidence
                    .then(|| serde_json::json!({ "agent_response_present": true }));
                let fallback_result = completion_context
                    .clone()
                    .map(|mut result| {
                        if let Some(obj) = result.as_object_mut() {
                            obj.insert(
                                "completion_source".to_string(),
                                serde_json::Value::String("recovery_db_fallback".to_string()),
                            );
                            obj.insert(
                                "needs_reconcile".to_string(),
                                serde_json::Value::Bool(true),
                            );
                        }
                        result
                    })
                    .unwrap_or_else(|| {
                        serde_json::json!({
                            "completion_source": "recovery_db_fallback",
                            "needs_reconcile": true,
                        })
                    });
                let mut dispatch_completed = recovered_dispatch_id.is_none();
                if let Some(ref did) = recovered_dispatch_id {
                    if !has_completion_evidence {
                        let ts = chrono::Local::now().format("%H:%M:%S");
                        tracing::warn!(
                            "  [{ts}] ⚠ recovery: refusing to complete work dispatch {did} without assistant response"
                        );
                    } else if let Some(engine) = &shared.policy.engine {
                        // #143: Use finalize_dispatch directly with retry.
                        for attempt in 1..=3u8 {
                            match crate::dispatch::finalize_dispatch_with_backends(
                                engine,
                                did,
                                "recovery_completed_during_downtime",
                                completion_context.as_ref(),
                            ) {
                                Ok(_) => {
                                    let ts = chrono::Local::now().format("%H:%M:%S");
                                    tracing::info!(
                                        "  [{ts}] ✓ recovery: completed dispatch {did} via finalize_dispatch"
                                    );
                                    let _ =
                                        super::turn_bridge::queue_dispatch_followup_with_handles(
                                            shared.pg_pool.as_ref(),
                                            did,
                                            "recovery_completed_during_downtime",
                                        )
                                        .await;
                                    dispatch_completed = true;
                                    break;
                                }
                                Err(e) => {
                                    let ts = chrono::Local::now().format("%H:%M:%S");
                                    tracing::warn!(
                                        "  [{ts}] ⚠ recovery: finalize_dispatch failed for {did} (attempt {attempt}/3): {e}"
                                    );
                                    if attempt < 3 {
                                        // #2428 H5: exponential backoff + jitter.
                                        tokio::time::sleep(recovery_retry_backoff(u32::from(
                                            attempt,
                                        )))
                                        .await;
                                    }
                                }
                            }
                        }
                        // All retries exhausted — use the canonical runtime-root
                        // Postgres fallback instead of mutating legacy SQLite state.
                        if !dispatch_completed {
                            dispatch_completed =
                                super::turn_bridge::runtime_db_fallback_complete_with_result(
                                    did,
                                    &fallback_result,
                                );
                            if dispatch_completed {
                                let _ = super::turn_bridge::queue_dispatch_followup_with_handles(
                                    shared.pg_pool.as_ref(),
                                    did,
                                    "recovery_completed_during_downtime_fallback",
                                )
                                .await;
                            }
                        }
                    } else {
                        // Db/Engine not available — fall back to direct dispatch update with retry
                        let payload = crate::services::dispatches::UpdateDispatchBody {
                                status: Some("completed".to_string()),
                                result: Some(completion_context.clone().map(|mut result| {
                                    if let Some(obj) = result.as_object_mut() {
                                        obj.insert(
                                            "completion_source".to_string(),
                                            serde_json::Value::String(
                                                "recovery_completed_during_downtime".to_string(),
                                            ),
                                        );
                                    }
                                    result
                                }).unwrap_or_else(|| {
                                    serde_json::json!({
                                        "completion_source": "recovery_completed_during_downtime"
                                    })
                                })),
                                allowed_from: None,
                            };
                        use super::internal_api::DispatchUpdateOutcome;
                        let mut already_terminal = false;
                        for attempt in 1..=3u8 {
                            match super::internal_api::update_dispatch(did, payload.clone()).await {
                                Ok(DispatchUpdateOutcome::Updated(_)) => {
                                    let ts = chrono::Local::now().format("%H:%M:%S");
                                    tracing::info!("  [{ts}] ✓ recovery: completed dispatch {did}");
                                    dispatch_completed = true;
                                    break;
                                }
                                Ok(DispatchUpdateOutcome::Conflict { body }) => {
                                    // #2194 follow-up: dispatch is already in a
                                    // terminal status. Treat as success — do NOT
                                    // run DB fallback, which would overwrite the
                                    // existing result.
                                    let ts = chrono::Local::now().format("%H:%M:%S");
                                    tracing::info!(
                                        dispatch_id = %did,
                                        response = %body,
                                        "  [{ts}] ✓ recovery: dispatch {did} already terminal (409); leaving prior result intact"
                                    );
                                    dispatch_completed = true;
                                    already_terminal = true;
                                    break;
                                }
                                Err(err) => {
                                    let ts = chrono::Local::now().format("%H:%M:%S");
                                    tracing::warn!(
                                        "  [{ts}] ⚠ recovery: dispatch {did} completion failed (attempt {attempt}/3): {err}"
                                    );
                                }
                            }
                            if attempt < 3 {
                                // #2428 H5: exponential backoff + jitter.
                                tokio::time::sleep(recovery_retry_backoff(u32::from(attempt)))
                                    .await;
                            }
                        }
                        // API retries exhausted — runtime-root DB fallback.
                        // Skip when the dispatch was already terminal (409) so we
                        // don't clobber its preserved result.
                        if !dispatch_completed && !already_terminal {
                            dispatch_completed =
                                super::turn_bridge::runtime_db_fallback_complete_with_result(
                                    did,
                                    &fallback_result,
                                );
                        }
                    }
                }
                // Only clear recovery bookkeeping if dispatch was completed (or no dispatch).
                // Preserving state on failure allows the next recovery pass to retry.
                if dispatch_completed {
                    clear_loaded_restart_report(restart_report.as_ref());
                    finish_recovered_turn_mailbox(
                        shared,
                        provider,
                        channel_id,
                        "recovery_completed_during_downtime",
                    )
                    .await;
                    super::inflight::clear_inflight_state_for_reconcile(provider, &state);
                } else if let Some(ref did) = recovered_dispatch_id {
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::warn!(
                        "  [{ts}] ❌ recovery: dispatch {did} completion failed — preserving state for next recovery pass"
                    );
                }
                continue;
            }

            // Agent may still be running.  If the tmux session is alive, clear
            // the restart report and fall through to normal recovery (which
            // re-attaches a watcher to pick up the remaining output).
            // If the session is dead, delegate to the flush loop for fallback.
            let tmux_name = restart_tmux_name;
            let Some(session_alive) =
                restart_execution_alive(shared, provider, &state, tmux_name.as_deref(), true).await
            else {
                continue;
            };
            // Derive channel_name from tmux session name if not in inflight state.
            // Validate before mutating restart-report state so other same-provider
            // bots do not log/clear reports for channels they do not own.
            let effective_channel_name = state.channel_name.clone().or_else(|| {
                tmux_name.as_deref().and_then(|name| {
                    crate::services::provider::parse_provider_and_channel_from_tmux_name(name)
                        .map(|(_, ch)| ch)
                })
            });
            let (allowlist_channel_id, provider_channel_name) =
                if let Some((pid, pname)) = super::resolve_thread_parent(http, channel_id).await {
                    (pid, pname.or(effective_channel_name.clone()))
                } else {
                    (channel_id, effective_channel_name.clone())
                };
            if let Err(reason) = validate_bot_channel_routing_with_provider_channel(
                &settings_snapshot,
                provider,
                allowlist_channel_id,
                effective_channel_name.as_deref(),
                provider_channel_name.as_deref(),
                is_dm,
            ) {
                // #3869: orphan→finalize, else preserve (`false` ⇒ suppress expected-skip logs).
                routing_orphan::route_recovery_skip(
                    http,
                    shared,
                    provider,
                    &state,
                    tmux_name.as_deref(),
                    reason,
                    false,
                )
                .await;
                continue;
            }

            if session_alive {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] ↻ restart report exists but tmux session alive for channel {}: clearing report, spawning watcher immediately",
                    state.channel_id
                );
                clear_loaded_restart_report(restart_report.as_ref());
                // Register session in-memory so handlers can find it.
                // Derive channel_name from tmux session name if not in inflight state.
                let effective_channel_name = state.channel_name.clone().or_else(|| {
                    tmux_name.as_deref().and_then(|name| {
                        crate::services::provider::parse_provider_and_channel_from_tmux_name(name)
                            .map(|(_, ch)| ch)
                    })
                });
                // Resolve thread parent so validation uses the same semantics
                // as normal message routing (router.rs).
                let (allowlist_channel_id, provider_channel_name) = if let Some((pid, pname)) =
                    super::resolve_thread_parent(http, channel_id).await
                {
                    (pid, pname.or(effective_channel_name.clone()))
                } else {
                    (channel_id, effective_channel_name.clone())
                };
                if let Err(reason) = validate_bot_channel_routing_with_provider_channel(
                    &settings_snapshot,
                    provider,
                    allowlist_channel_id,
                    effective_channel_name.as_deref(),
                    provider_channel_name.as_deref(),
                    is_dm,
                ) {
                    // #3869: orphan→finalize, else preserve (`true` ⇒ log skips).
                    routing_orphan::route_recovery_skip(
                        http,
                        shared,
                        provider,
                        &state,
                        tmux_name.as_deref(),
                        reason,
                        true,
                    )
                    .await;
                    continue;
                }
                {
                    let seed = crate::services::discord::scheduled_turn::channel_session_seed(
                        shared.pg_pool.as_ref(),
                        &state,
                    )
                    .await;
                    let mut data = shared.core.lock().await;
                    let session =
                        data.sessions
                            .entry(channel_id)
                            .or_insert_with(|| DiscordSession {
                                session_id: seed,
                                memento_context_loaded: false,
                                memento_reflected: false,
                                current_path: None,
                                history: Vec::new(),
                                pending_uploads: Vec::new(),
                                cleared: false,
                                channel_id: Some(state.channel_id),
                                channel_name: effective_channel_name.clone(),
                                category_name: None,
                                last_active: tokio::time::Instant::now(),
                                worktree: None,
                                born_generation: super::runtime_store::process_generation(),
                            });
                    session.channel_id = Some(state.channel_id);
                    session.last_active = tokio::time::Instant::now();
                    if session.channel_name.is_none() {
                        session.channel_name = effective_channel_name;
                    }
                    restore_recovered_session_worktree(session, &state);
                }

                let finish_mailbox_on_completion =
                    reregister_active_turn_from_inflight(shared, &state).await;
                consume_refused_o_restart_marker(
                    shared,
                    provider,
                    &state,
                    finish_mailbox_on_completion,
                );
                restore_admitted_native_stop_pin(shared, &state).await;

                // Spawn the tmux watcher immediately rather than deferring to
                // restore_tmux_watchers(): the "watcher will adopt" approach raced
                // — the session could die in the ~50s gap and lose the response.
                if let Some(ref tmux_session_name) = tmux_name {
                    if let Some((output_path, initial_offset, current_len, truncated)) =
                        restart_report_watcher_start(tmux_session_name, &state)
                    {
                        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                        let paused = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                        let resume_offset = std::sync::Arc::new(std::sync::Mutex::new(None::<u64>));
                        let pause_epoch = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
                        let turn_delivered =
                            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                        let last_heartbeat_ts_ms = std::sync::Arc::new(
                            std::sync::atomic::AtomicI64::new(super::tmux_watcher_now_ms()),
                        );
                        let handle = TmuxWatcherHandle {
                            tmux_session_name: tmux_session_name.clone(),
                            output_path: output_path.clone(),
                            paused: paused.clone(),
                            resume_offset: resume_offset.clone(),
                            cancel: cancel.clone(),
                            pause_epoch: pause_epoch.clone(),
                            turn_delivered: turn_delivered.clone(),
                            last_heartbeat_ts_ms: last_heartbeat_ts_ms.clone(),
                        };
                        let watcher_claimed = {
                            #[cfg(unix)]
                            {
                                let host = super::tmux::watch_host_of(
                                    shared,
                                    provider,
                                    channel_id.get(),
                                    tmux_session_name,
                                )
                                .await;
                                let claim = super::tmux::claim_or_reuse_watcher_for_host(
                                    &shared.tmux_watchers,
                                    channel_id,
                                    handle,
                                    provider,
                                    "restart_report_recovery",
                                    super::tmux::thread_follow_up_parent_channel_id(
                                        channel_id,
                                        state.logical_channel_id,
                                        state.thread_id,
                                    ),
                                    host,
                                );
                                claim.is_ok_and(|claim| claim.should_spawn())
                            }
                            #[cfg(not(unix))]
                            {
                                let _ = handle;
                                false
                            }
                        };
                        if watcher_claimed {
                            shared
                                .restart
                                .recovering_channels
                                .insert(channel_id, std::time::Instant::now());
                            let ts2 = chrono::Local::now().format("%H:%M:%S");
                            if truncated {
                                tracing::info!(
                                    "  [{ts2}] ↻ recovery: output truncated for #{} (saved offset {}, file len {}), restarting watcher from 0",
                                    tmux_session_name,
                                    state.last_offset,
                                    current_len
                                );
                            }
                            tracing::info!(
                                "  [{ts2}] 👁 recovery: spawned watcher for #{} at offset {}",
                                tmux_session_name,
                                initial_offset
                            );
                            #[cfg(unix)]
                            {
                                let restored_turn =
                                    super::tmux::restored_watcher_turn_from_inflight(
                                        &state,
                                        tmux_session_name,
                                        finish_mailbox_on_completion,
                                    );
                                shared.record_tmux_watcher_reconnect(channel_id);
                                super::task_supervisor::spawn_observed_tmux_watcher(
                                    "recovery_tmux_output_watcher_with_restore",
                                    shared.clone(),
                                    tmux_session_name.clone(),
                                    cancel.clone(),
                                    super::tmux::tmux_output_watcher_with_restore(
                                        channel_id,
                                        http.clone(),
                                        shared.clone(),
                                        output_path,
                                        tmux_session_name.clone(),
                                        initial_offset,
                                        cancel,
                                        paused,
                                        resume_offset,
                                        pause_epoch,
                                        turn_delivered,
                                        last_heartbeat_ts_ms,
                                        restored_turn,
                                    ),
                                );
                            }
                        }
                    }
                }

                // Keep the inflight state until the watcher either relays the
                // final response or triggers watcher-death handoff. Clearing it
                // here breaks the handoff path if the recovered tmux session
                // dies before producing a result.
                continue;
            } else {
                let ts = chrono::Local::now().format("%H:%M:%S");
                if let Some(diag) = tmux_name.as_deref().and_then(|name| {
                    build_tmux_death_diagnostic(name, output_path_for_check.as_deref())
                }) {
                    tracing::info!(
                        "  [{ts}] ↻ restart report exists but tmux session is dead for channel {}: clearing report, continuing with direct fallback recovery ({diag})",
                        state.channel_id
                    );
                } else {
                    tracing::info!(
                        "  [{ts}] ↻ restart report exists but tmux session is dead for channel {}: clearing report, continuing with direct fallback recovery",
                        state.channel_id
                    );
                }
                clear_loaded_restart_report(restart_report.as_ref());
            }
        }

        // current_msg_id/user_msg_id == 0 are LEGITIMATE (TUI-direct / un-anchored
        // recovery turn). `MessageId::new(0)` PANICS, and this loop runs inline at
        // startup, so one such inflight would abort it before `reconcile_done` is
        // set → provider permanently degraded. Carry both as `Option`, skip the
        // placeholder/analytics step per use site, still recover the tmux session.
        let current_msg_id = optional_message_id(state.current_msg_id);
        let user_msg_id = optional_message_id(state.user_msg_id);
        let channel_name = state.channel_name.clone();
        let tmux_session_name = restore_tmux_session_name(provider, &state);
        let channel_name = channel_name.or_else(|| {
            tmux_session_name.as_deref().and_then(|name| {
                crate::services::provider::parse_provider_and_channel_from_tmux_name(name)
                    .map(|(_, ch)| ch)
            })
        });
        // Resolve thread parent so validation uses the same semantics
        // as normal message routing (router.rs).
        let (allowlist_channel_id, provider_channel_name) =
            if let Some((pid, pname)) = super::resolve_thread_parent(http, channel_id).await {
                (pid, pname.or(channel_name.clone()))
            } else {
                (channel_id, channel_name.clone())
            };
        if let Err(reason) = validate_bot_channel_routing_with_provider_channel(
            &settings_snapshot,
            provider,
            allowlist_channel_id,
            channel_name.as_deref(),
            provider_channel_name.as_deref(),
            is_dm,
        ) {
            routing_orphan::route_recovery_skip(
                http,
                shared,
                provider,
                &state,
                tmux_session_name.as_deref(),
                reason,
                true,
            )
            .await;
            continue;
        }
        let (fallback_output, fallback_input) = tmux_session_name
            .as_deref()
            .map(tmux_runtime_paths)
            .unwrap_or_else(|| (String::new(), String::new()));
        let runtime_kind = state.runtime_kind_for_recovery();
        let output_path = recovery_output_path_with_tmux_fallback(&state, fallback_output);
        let input_fifo_path = if runtime_kind.requires_input_fifo() {
            state
                .input_fifo_path
                .clone()
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    if !fallback_input.is_empty() {
                        Some(fallback_input.clone())
                    } else {
                        None
                    }
                })
        } else {
            state.input_fifo_path.clone().filter(|s| !s.is_empty())
        };
        // Check exit reason file for post-mortem diagnostics
        if let Some(ref op) = output_path {
            let exit_reason_path = format!("{}.exit_reason", op);
            if let Ok(reason) = std::fs::read_to_string(&exit_reason_path) {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] 🔍 exit_reason for channel {}: {}",
                    state.channel_id,
                    reason.trim()
                );
                // Clean up exit reason file after reading
                let _ = std::fs::remove_file(&exit_reason_path);
            }
        }

        let terminal_success_end = output_path
            .as_deref()
            .and_then(|path| success_result_end_offset_after_offset(path, state.last_offset));
        let output_already_completed = terminal_success_end.is_some();
        let terminal_success_drained = match (output_path.as_deref(), terminal_success_end) {
            (Some(path), Some(confirmed_end)) => {
                terminal_success_output_drained_for_recovery(
                    path,
                    confirmed_end,
                    tmux_session_name.as_deref(),
                )
                .await
            }
            (None, Some(_)) => true,
            _ => false,
        };
        if output_already_completed && !terminal_success_drained {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::warn!(
                "  [{ts}] ⚠ recovery: terminal success observed for channel {} but tmux output has not stayed drained; reattaching watcher",
                state.channel_id
            );
        }
        let output_has_new_bytes = output_path
            .as_deref()
            .map(|path| output_has_bytes_after_offset(path, state.last_offset))
            .unwrap_or(false);

        if can_fast_path_captured_full_response(&state, terminal_success_drained) {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] ↻ recovery fast-path: delivering captured full_response for channel {}",
                state.channel_id,
            );

            let assistant_response = state.full_response.clone();
            let final_text =
                super::formatting::format_for_discord_with_provider(&assistant_response, provider);
            let recovery_context = RecoveryDeliveryContext::from_state(
                shared,
                provider,
                &state,
                terminal_success_end.map(|confirmed_end| (state.last_offset, confirmed_end)),
                shared.restart.current_generation,
            );
            let relay_ok = relay_recovery_body_to_placeholder(
                http,
                shared,
                &state,
                channel_id,
                current_msg_id,
                &final_text,
                recovery_context.as_ref(),
            )
            .await
            .delivered();

            if !should_advance_recovery_dispatch_after_relay(relay_ok) {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::warn!(
                    "  [{ts}] ⚠ recovery: Discord relay failed before dispatch completion — preserving inflight for retry"
                );
                continue;
            }
            // Settle before the visible completion, which may already drop the row.
            super::analytics_transcript::settle_recovered_answer(
                shared.pg_pool.as_ref(),
                &state,
                &assistant_response,
            )
            .await;
            let visible_outcome = complete_recovery_visible_turn(
                http,
                shared,
                provider,
                &state,
                false,
                "captured_full_response",
            )
            .await;
            if !visible_outcome.should_proceed() {
                // Reserved for future non-proceeding recovery outcomes.
                // A TUI quiescence timeout is not one: terminal delivery
                // evidence is authoritative for mailbox/inflight cleanup.
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::warn!(
                    provider = %provider.as_str(),
                    channel_id = channel_id.get(),
                    "[{ts}] ⚠ recovery (captured_full_response) deferred by non-proceeding visible outcome"
                );
                continue;
            }

            let recovered_dispatch_id = parse_dispatch_id(&state.user_text)
                .or(lookup_pending_dispatch_for_thread(shared.api_port, state.channel_id).await);
            let role_binding = resolve_role_binding(channel_id, state.channel_name.as_deref());
            let duration_ms =
                recovered_turn_duration_ms(Some(state.started_at.as_str())).unwrap_or(0);
            let has_completion_evidence = if shared.pg_pool.is_some() {
                // No user message (user_msg_id == 0) → no analytics row to
                // key (`discord:<channel>:0` would be bogus); skip the
                // analytics persist but still write the transcript.
                if let Some(user_msg_id) = user_msg_id {
                    super::turn_bridge::persist_turn_analytics_row_with_handles(
                        shared.pg_pool.as_ref(),
                        provider,
                        channel_id,
                        user_msg_id,
                        role_binding.as_ref(),
                        recovered_dispatch_id
                            .as_deref()
                            .or(state.dispatch_id.as_deref()),
                        state.session_key.as_deref(),
                        state.session_id.as_deref(),
                        &state,
                        TurnTokenUsage::default(),
                        duration_ms,
                    );
                }
                persist_recovered_transcript(
                    shared.pg_pool.as_ref(),
                    provider,
                    &state,
                    recovered_dispatch_id
                        .as_deref()
                        .or(state.dispatch_id.as_deref()),
                    &assistant_response,
                )
                .await
            } else {
                !assistant_response.trim().is_empty()
            };
            let completion_context = has_completion_evidence
                .then(|| serde_json::json!({ "agent_response_present": true }));
            let fallback_result = completion_context
                .clone()
                .map(|mut result| {
                    if let Some(obj) = result.as_object_mut() {
                        obj.insert(
                            "completion_source".to_string(),
                            serde_json::Value::String(
                                "recovery_captured_full_response_db_fallback".to_string(),
                            ),
                        );
                        obj.insert("needs_reconcile".to_string(), serde_json::Value::Bool(true));
                    }
                    result
                })
                .unwrap_or_else(|| {
                    serde_json::json!({
                        "completion_source": "recovery_captured_full_response_db_fallback",
                        "needs_reconcile": true,
                    })
                });
            let mut dispatch_completed = recovered_dispatch_id.is_none();
            if let Some(ref did) = recovered_dispatch_id {
                let dispatch_type = super::internal_api::lookup_dispatch_type(did)
                    .await
                    .ok()
                    .flatten();

                match dispatch_type.as_deref() {
                    Some("implementation") | Some("rework") => {
                        if !has_completion_evidence {
                            let ts = chrono::Local::now().format("%H:%M:%S");
                            tracing::warn!(
                                "  [{ts}] ⚠ recovery: refusing to complete work dispatch {did} without assistant response"
                            );
                        } else if let Some(engine) = &shared.policy.engine {
                            for attempt in 1..=3u8 {
                                match crate::dispatch::finalize_dispatch_with_backends(
                                    engine,
                                    did,
                                    "recovery_captured_full_response",
                                    completion_context.as_ref(),
                                ) {
                                    Ok(_) => {
                                        let ts = chrono::Local::now().format("%H:%M:%S");
                                        tracing::info!(
                                            "  [{ts}] ✓ recovery: completed dispatch {did} via finalize_dispatch"
                                        );
                                        let _ =
                                            super::turn_bridge::queue_dispatch_followup_with_handles(
                                                shared.pg_pool.as_ref(),
                                                did,
                                                "recovery_captured_full_response",
                                            )
                                            .await;
                                        dispatch_completed = true;
                                        break;
                                    }
                                    Err(e) => {
                                        let ts = chrono::Local::now().format("%H:%M:%S");
                                        tracing::warn!(
                                            "  [{ts}] ⚠ recovery: finalize_dispatch failed for {did} (attempt {attempt}/3): {e}"
                                        );
                                        if attempt < 3 {
                                            // #2428 H5: exponential backoff + jitter.
                                            tokio::time::sleep(recovery_retry_backoff(u32::from(
                                                attempt,
                                            )))
                                            .await;
                                        }
                                    }
                                }
                            }
                            if !dispatch_completed {
                                dispatch_completed =
                                    super::turn_bridge::runtime_db_fallback_complete_with_result(
                                        did,
                                        &fallback_result,
                                    );
                                if dispatch_completed {
                                    let _ =
                                        super::turn_bridge::queue_dispatch_followup_with_handles(
                                            shared.pg_pool.as_ref(),
                                            did,
                                            "recovery_captured_full_response_fallback",
                                        )
                                        .await;
                                }
                            }
                        } else {
                            dispatch_completed =
                                super::turn_bridge::runtime_db_fallback_complete_with_result(
                                    did,
                                    &fallback_result,
                                );
                            if dispatch_completed {
                                let _ = super::turn_bridge::queue_dispatch_followup_with_handles(
                                    shared.pg_pool.as_ref(),
                                    did,
                                    "recovery_captured_full_response_runtime_fallback",
                                )
                                .await;
                            }
                        }
                        if !dispatch_completed {
                            let ts = chrono::Local::now().format("%H:%M:%S");
                            tracing::warn!(
                                "  [{ts}] ❌ recovery: dispatch {did} completion failed — preserving state for retry"
                            );
                        }
                    }
                    Some(_) => {
                        dispatch_completed = true;
                    }
                    None => {
                        let ts = chrono::Local::now().format("%H:%M:%S");
                        tracing::warn!(
                            "  [{ts}] ⚠ recovery: cannot determine dispatch type for {did} — preserving state"
                        );
                    }
                }
            }

            if dispatch_completed {
                finish_recovered_turn_mailbox(
                    shared,
                    provider,
                    channel_id,
                    "recovery_captured_full_response",
                )
                .await;
                super::inflight::clear_inflight_state_for_reconcile(provider, &state);
            }
            continue;
        }
        if terminal_success_drained {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] ✓ recovering completed turn for channel {}: output contains result after offset {}",
                state.channel_id,
                state.last_offset
            );
            let (recovered_session_id, recovered_usage) = output_path
                .as_deref()
                .map(|path| {
                    extract_turn_analytics_from_output(
                        path,
                        state.turn_start_offset.unwrap_or(state.last_offset),
                    )
                })
                .unwrap_or((None, None));
            // Deliver the result to Discord before clearing the inflight state
            let extracted = output_path
                .as_deref()
                .map(|p| extract_response_from_output(p, state.last_offset))
                .unwrap_or_default();
            let assistant_response = if extracted.trim().is_empty() {
                state.full_response.clone()
            } else {
                extracted
            };
            let final_text = if assistant_response.trim().is_empty() {
                RECOVERED_WITHOUT_TEXT.to_string()
            } else {
                super::formatting::format_for_discord_with_provider(&assistant_response, provider)
            };
            // #225 P1-1: Track relay success — only clear inflight if Discord delivery succeeds
            let recovery_context = RecoveryDeliveryContext::from_state(
                shared,
                provider,
                &state,
                terminal_success_end.map(|confirmed_end| (state.last_offset, confirmed_end)),
                shared.restart.current_generation,
            );
            let relay_ok = relay_recovery_body_to_placeholder(
                http,
                shared,
                &state,
                channel_id,
                current_msg_id,
                &final_text,
                recovery_context.as_ref(),
            )
            .await
            .delivered();

            if !should_advance_recovery_dispatch_after_relay(relay_ok) {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::warn!(
                    "  [{ts}] ⚠ recovery: Discord relay failed before dispatch completion — preserving inflight for retry"
                );
                continue;
            }
            // Settle before the visible completion, which may already drop the row.
            super::analytics_transcript::settle_recovered_answer(
                shared.pg_pool.as_ref(),
                &state,
                &assistant_response,
            )
            .await;
            // Mark user message as completed only after Discord terminal delivery commits.
            let visible_outcome = complete_recovery_visible_turn(
                http,
                shared,
                provider,
                &state,
                false,
                "output_completed",
            )
            .await;
            if !visible_outcome.should_proceed() {
                // Reserved for future non-proceeding recovery outcomes.
                // A TUI quiescence timeout is not one: terminal delivery
                // evidence is authoritative for mailbox/inflight cleanup.
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::warn!(
                    provider = %provider.as_str(),
                    channel_id = channel_id.get(),
                    "[{ts}] ⚠ recovery (output_completed) deferred by non-proceeding visible outcome"
                );
                continue;
            }

            // Complete the dispatch if this was an implementation/rework turn.
            // Review dispatches require the verdict flow (review_verdict.rs)
            // and must not be generically finalized here.
            // #225 P1-3: Use DB lookup for dispatch ID (text parsing fails in unified threads)
            let recovered_dispatch_id = parse_dispatch_id(&state.user_text)
                .or(lookup_pending_dispatch_for_thread(shared.api_port, state.channel_id).await);
            let role_binding = resolve_role_binding(channel_id, state.channel_name.as_deref());
            let duration_ms =
                recovered_turn_duration_ms(Some(state.started_at.as_str())).unwrap_or(0);
            let has_completion_evidence = if shared.pg_pool.is_some() {
                // No user message (user_msg_id == 0) → no analytics row to
                // key (`discord:<channel>:0` would be bogus); skip the
                // analytics persist but still write the transcript.
                if let Some(user_msg_id) = user_msg_id {
                    super::turn_bridge::persist_turn_analytics_row_with_handles(
                        shared.pg_pool.as_ref(),
                        provider,
                        channel_id,
                        user_msg_id,
                        role_binding.as_ref(),
                        recovered_dispatch_id
                            .as_deref()
                            .or(state.dispatch_id.as_deref()),
                        state.session_key.as_deref(),
                        recovered_session_id
                            .as_deref()
                            .or(state.session_id.as_deref()),
                        &state,
                        recovered_usage.unwrap_or_default(),
                        duration_ms,
                    );
                }
                persist_recovered_transcript(
                    shared.pg_pool.as_ref(),
                    provider,
                    &state,
                    recovered_dispatch_id
                        .as_deref()
                        .or(state.dispatch_id.as_deref()),
                    &assistant_response,
                )
                .await
            } else {
                !assistant_response.trim().is_empty()
            };
            let completion_context = has_completion_evidence
                .then(|| serde_json::json!({ "agent_response_present": true }));
            let fallback_result = completion_context
                .clone()
                .map(|mut result| {
                    if let Some(obj) = result.as_object_mut() {
                        obj.insert(
                            "completion_source".to_string(),
                            serde_json::Value::String("recovery_output_db_fallback".to_string()),
                        );
                        obj.insert("needs_reconcile".to_string(), serde_json::Value::Bool(true));
                    }
                    result
                })
                .unwrap_or_else(|| {
                    serde_json::json!({
                        "completion_source": "recovery_output_db_fallback",
                        "needs_reconcile": true,
                    })
                });
            let mut dispatch_completed = recovered_dispatch_id.is_none();
            if let Some(ref did) = recovered_dispatch_id {
                let dispatch_type = super::internal_api::lookup_dispatch_type(did)
                    .await
                    .ok()
                    .flatten();

                match dispatch_type.as_deref() {
                    Some("implementation") | Some("rework") => {
                        if !has_completion_evidence {
                            let ts = chrono::Local::now().format("%H:%M:%S");
                            tracing::warn!(
                                "  [{ts}] ⚠ recovery: refusing to complete work dispatch {did} without assistant response"
                            );
                        } else if let Some(engine) = &shared.policy.engine {
                            for attempt in 1..=3u8 {
                                match crate::dispatch::finalize_dispatch_with_backends(
                                    engine,
                                    did,
                                    "recovery_output_completed",
                                    completion_context.as_ref(),
                                ) {
                                    Ok(_) => {
                                        let ts = chrono::Local::now().format("%H:%M:%S");
                                        tracing::info!(
                                            "  [{ts}] ✓ recovery: completed dispatch {did} via finalize_dispatch"
                                        );
                                        let _ =
                                            super::turn_bridge::queue_dispatch_followup_with_handles(
                                                shared.pg_pool.as_ref(),
                                                did,
                                                "recovery_output_completed",
                                            )
                                            .await;
                                        dispatch_completed = true;
                                        break;
                                    }
                                    Err(e) => {
                                        let ts = chrono::Local::now().format("%H:%M:%S");
                                        tracing::warn!(
                                            "  [{ts}] ⚠ recovery: finalize_dispatch failed for {did} (attempt {attempt}/3): {e}"
                                        );
                                        if attempt < 3 {
                                            // #2428 H5: exponential backoff + jitter.
                                            tokio::time::sleep(recovery_retry_backoff(u32::from(
                                                attempt,
                                            )))
                                            .await;
                                        }
                                    }
                                }
                            }
                            if !dispatch_completed {
                                dispatch_completed =
                                    super::turn_bridge::runtime_db_fallback_complete_with_result(
                                        did,
                                        &fallback_result,
                                    );
                                if dispatch_completed {
                                    let _ =
                                        super::turn_bridge::queue_dispatch_followup_with_handles(
                                            shared.pg_pool.as_ref(),
                                            did,
                                            "recovery_output_completed_fallback",
                                        )
                                        .await;
                                }
                            }
                        } else {
                            dispatch_completed =
                                super::turn_bridge::runtime_db_fallback_complete_with_result(
                                    did,
                                    &fallback_result,
                                );
                            if dispatch_completed {
                                let _ = super::turn_bridge::queue_dispatch_followup_with_handles(
                                    shared.pg_pool.as_ref(),
                                    did,
                                    "recovery_output_completed_runtime_fallback",
                                )
                                .await;
                            }
                        }
                        if !dispatch_completed {
                            let ts = chrono::Local::now().format("%H:%M:%S");
                            tracing::warn!(
                                "  [{ts}] ❌ recovery: dispatch {did} completion failed — preserving state for retry"
                            );
                        }
                    }
                    Some(_) => {
                        // Non-work dispatches (review, review-decision) need
                        // their own explicit API completion flow. Clear inflight
                        // but leave dispatch status untouched.
                        dispatch_completed = true;
                    }
                    None => {
                        // DB unavailable — cannot determine dispatch type.
                        // Preserve inflight state so the next recovery pass can retry.
                        let ts = chrono::Local::now().format("%H:%M:%S");
                        tracing::warn!(
                            "  [{ts}] ⚠ recovery: cannot determine dispatch type for {did} — preserving state"
                        );
                    }
                }
            }

            // #225 P1-1: Only clear inflight if both dispatch completed AND relay succeeded.
            // If relay failed, preserve inflight for retry on next startup.
            if dispatch_completed {
                finish_recovered_turn_mailbox(
                    shared,
                    provider,
                    channel_id,
                    "recovery_output_completed",
                )
                .await;
                super::inflight::clear_inflight_state_for_reconcile(provider, &state);
            }
            continue;
        }

        if !output_has_new_bytes
            && recovery_has_post_work_ready_evidence(&state)
            && tmux_session_name.as_deref().is_some_and(|name| {
                inflight_or_legacy_tmux_ready_for_input(provider, &state, name, true)
            })
        {
            if settle_ready_without_output(shared, provider, &state, |final_text| {
                let state = &state;
                async move {
                    relay_captured_recovery_terminal_notice(
                        http,
                        shared,
                        provider,
                        state,
                        &final_text,
                    )
                    .await
                }
            })
            .await
            {
                continue;
            }
        }

        let Some(can_recover) = restart_execution_alive(
            shared,
            provider,
            &state,
            tmux_session_name.as_deref(),
            false,
        )
        .await
        else {
            continue;
        };

        if !can_recover {
            let ts = chrono::Local::now().format("%H:%M:%S");
            // Even without a live tmux session, the output file may contain
            // response data. Try extracting from the full file first, then
            // fall back to saved partial response.
            let extracted_full = output_path
                .as_deref()
                .map(|p| extract_response_from_output(p, 0))
                .unwrap_or_default();
            let best_response = if !extracted_full.trim().is_empty() {
                extracted_full
            } else {
                state.full_response.clone()
            };
            let stale_text = interrupted_recovery_message(&state, &best_response);
            let death_diag = tmux_session_name
                .as_deref()
                .and_then(|name| build_tmux_death_diagnostic(name, output_path.as_deref()));
            if let Some(ref diag) = death_diag {
                tracing::info!(
                    "  [{ts}] ⚠ cannot recover inflight turn for channel {}: tmux session missing (response len: {}, {diag})",
                    state.channel_id,
                    best_response.len()
                );
            } else {
                tracing::info!(
                    "  [{ts}] ⚠ cannot recover inflight turn for channel {}: tmux session missing (response len: {})",
                    state.channel_id,
                    best_response.len()
                );
            }
            let outcome =
                relay_recovery_body_notice(http, shared, provider, &state, &stale_text).await;
            if let Some(ref sk) = state.session_key {
                crate::services::termination_audit::record_termination_with_handles(
                    shared.pg_pool.as_ref(),
                    sk,
                    state.dispatch_id.as_deref(),
                    "recovery",
                    "restart_session_missing",
                    Some("tmux session missing after restart"),
                    death_diag.as_deref(),
                    Some(state.last_offset),
                    Some(false),
                );
            }
            save_missing_session_handoff(provider, &state, &best_response);
            // Handoff already saved above for every outcome (last arg).
            dispose_recovery_relay_outcome(
                shared,
                provider,
                &state,
                outcome,
                false,
                "recovery_missing_tmux",
                "missing_tmux",
                &best_response,
                true,
            )
            .await;
            continue;
        }

        let Some(tmux_session_name) = tmux_session_name else {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] ⚠ clearing inflight turn for channel {}: tmux session name missing",
                state.channel_id
            );
            let text = stale_inflight_message("tmux session name missing during recovery");
            let outcome =
                relay_recovery_terminal_notice(http, shared, provider, &state, &text).await;
            // #3297 finding 4: past the can_recover gate tmux absence is NOT
            // established — tmux_alive=true forbids budget force-clear here.
            dispose_recovery_relay_outcome(
                shared,
                provider,
                &state,
                outcome,
                true,
                "recovery_missing_tmux_name",
                "missing_tmux_name",
                &state.full_response,
                false,
            )
            .await;
            continue;
        };
        let Some(output_path) = output_path else {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] ⚠ clearing inflight turn for channel {}: output path missing",
                state.channel_id
            );
            let text = stale_inflight_message("output path missing during recovery");
            let outcome =
                relay_recovery_terminal_notice(http, shared, provider, &state, &text).await;
            // #3297 finding 4: tmux session existence was confirmed above
            // (can_recover consumed the missing-tmux rows) — tmux_alive=true,
            // so the budget can never clear a possibly-live pane here.
            dispose_recovery_relay_outcome(
                shared,
                provider,
                &state,
                outcome,
                true,
                "recovery_missing_output_path",
                "missing_output_path",
                &state.full_response,
                false,
            )
            .await;
            continue;
        };
        let input_fifo_path = match recovery_input_fifo_for_runtime(runtime_kind, input_fifo_path) {
            Ok(path) => path,
            Err(reason) => {
                // #2235: when the inflight row was written without a stamped
                // `runtime_kind` (legacy pre-v8 row, hook-endpoint race, or a
                // future variant this binary doesn't recognize),
                // `runtime_kind_for_recovery` had to guess. If the guess
                // requires a FIFO that the row never carried, surfacing a
                // user-visible "input fifo path missing" notice misleads the
                // operator. Skip with a runtime-format notice and let the next
                // turn re-establish state from scratch.
                let runtime_kind_was_inferred = state.runtime_kind.is_none();
                if runtime_kind_was_inferred {
                    runtime_kind_skip::settle(shared, provider, &state, SkipReason::Missing).await;
                    super::inflight::clear_inflight_state_for_reconcile(provider, &state);
                    continue;
                }
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] ⚠ clearing inflight turn for channel {}: input fifo path missing (runtime={})",
                    state.channel_id,
                    runtime_kind.as_str()
                );
                let text = stale_inflight_message(reason);
                let outcome =
                    relay_recovery_terminal_notice(http, shared, provider, &state, &text).await;
                // #3297 finding 4: tmux existence already confirmed —
                // tmux_alive=true (budget clear forbidden; permanent only).
                dispose_recovery_relay_outcome(
                    shared,
                    provider,
                    &state,
                    outcome,
                    true,
                    "recovery_missing_input_fifo",
                    "missing_input_fifo",
                    &state.full_response,
                    false,
                )
                .await;
                continue;
            }
        };

        if recovery_terminal_delivery_already_committed(&state) {
            // #3610 PR-2: the #3607 backstop — this row's terminal answer WAS
            // committed, but it may have since vanished from Discord. Behind a
            // default-OFF flag, probe the recorded anchor and repost (send-new) iff
            // it is permanently gone. Flag OFF → `enabled()` is false so the whole
            // block is skipped and the legacy finish+clear below runs byte-identically.
            // #3918: the committed answer's anchor may have vanished — run the
            // anchor-repost send-new fallback AND its on-disk row disposition in
            // `recovery_paths::restart`. `true` ⇒ the row is fully handled
            // (relayed + disposed, OR the pre-send bump did not durably persist so
            // the send was REFUSED and the row deliberately PRESERVED for a later
            // boot) → `continue` WITHOUT the legacy committed clear, which would
            // otherwise drop an IoError-deferred answer or delete a newer turn's
            // row. `false` ⇒ no repost needed/possible → fall through to the clear.
            // Flag OFF short-circuits before the call, so the dark deploy stays a
            // byte-for-byte no-op.
            if recovery_paths::shared::recovery_anchor_repost_enabled()
                && recovery_paths::restart::recover_committed_anchor_repost(
                    http,
                    shared,
                    provider,
                    &state,
                    &state.full_response,
                )
                .await
            {
                continue;
            }
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                provider = %provider.as_str(),
                channel_id = state.channel_id,
                user_msg_id = state.user_msg_id,
                "  [{ts}] ✓ recovery: clearing delivered inflight before watcher re-register; terminal response already reached Discord"
            );
            finish_recovered_turn_mailbox(
                shared,
                provider,
                channel_id,
                "recovery_terminal_delivery_already_committed",
            )
            .await;
            super::inflight::clear_inflight_state_for_reconcile(provider, &state);
            continue;
        }

        // If the tmux pane is alive, skip the recovery reader entirely. The idle
        // session gets a watcher immediately rather than deferring to
        // restore_tmux_watchers() — that ~50s gap raced and lost the response.
        let Some(pane_alive) =
            restart_execution_alive(shared, provider, &state, Some(&tmux_session_name), true).await
        else {
            continue;
        };
        if pane_alive {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] ↻ inflight recovery: pane alive for channel {}, spawning watcher immediately",
                state.channel_id
            );
            // Register session in-memory so handlers can find it.
            let effective_channel_name = channel_name.clone().or_else(|| {
                crate::services::provider::parse_provider_and_channel_from_tmux_name(
                    &tmux_session_name,
                )
                .map(|(_, ch)| ch)
            });
            {
                let persisted_session_path = load_last_session_path(
                    shared.pg_pool.as_ref(),
                    &shared.token_hash,
                    channel_id.get(),
                );
                let recovery_adk_cwd = match recovery_spawn_adk_cwd(&state, persisted_session_path)
                {
                    Ok(path) => path,
                    Err(error) => {
                        let dispatch_id = state
                            .dispatch_id
                            .clone()
                            .or_else(|| parse_dispatch_id(&state.user_text));
                        let ts = chrono::Local::now().format("%H:%M:%S");
                        tracing::error!("  [{ts}] {error}; main-workspace fallback blocked");
                        // #3562: back-trace the recovery to a specific agent/turn.
                        let recovery_turn_id =
                            super::analytics_transcript::recovered_transcript_turn_id(
                                state.channel_id,
                                state.user_msg_id,
                                state.session_key.as_deref(),
                                state.turn_start_offset,
                                &state.started_at,
                            );
                        let recovery_agent_id =
                            resolve_role_binding(channel_id, state.channel_name.as_deref())
                                .map(|b| b.role_id);
                        crate::services::observability::emit_recovery_fired(
                            provider.as_str(),
                            state.channel_id,
                            dispatch_id.as_deref(),
                            state.session_key.as_deref(),
                            Some(recovery_turn_id.as_str()),
                            recovery_agent_id.as_deref(),
                            "worktree_missing_main_fallback_blocked",
                        );
                        emit_recovery_quality_event(
                            provider,
                            state.channel_id,
                            dispatch_id.as_deref(),
                            state.session_key.as_deref(),
                            Some(recovery_turn_id.as_str()),
                            recovery_agent_id.as_deref(),
                            "worktree_missing_main_fallback_blocked",
                        );
                        let recovery_context = RecoveryDeliveryContext::from_state(
                            shared,
                            provider,
                            &state,
                            None,
                            shared.restart.current_generation,
                        );
                        let relay_ok =
                            super::completion_delivery::observe_worktree_recovery_refusal(
                                &state,
                                relay_recovered_terminal_text_to_placeholder(
                                    http,
                                    shared,
                                    channel_id,
                                    current_msg_id,
                                    &format!("❌ {error}\nmain workspace fallback blocked."),
                                    recovery_context.as_ref(),
                                ),
                            )
                            .await
                            .delivered();
                        if should_advance_recovery_dispatch_after_relay(relay_ok) {
                            super::turn_bridge::fail_dispatch_with_retry(
                                shared.api_port,
                                dispatch_id.as_deref(),
                                &error,
                            )
                            .await;
                            clear_loaded_restart_report(restart_report.as_ref());
                            super::inflight::clear_inflight_state_for_reconcile(provider, &state);
                        } else {
                            let ts = chrono::Local::now().format("%H:%M:%S");
                            tracing::warn!(
                                "  [{ts}] ⚠ recovery: worktree error relay failed before dispatch failure — preserving inflight for retry"
                            );
                        }
                        continue;
                    }
                };
                let seed = crate::services::discord::scheduled_turn::channel_session_seed(
                    shared.pg_pool.as_ref(),
                    &state,
                )
                .await;
                let mut data = shared.core.lock().await;
                let session = data
                    .sessions
                    .entry(channel_id)
                    .or_insert_with(|| DiscordSession {
                        session_id: seed,
                        memento_context_loaded: false,
                        memento_reflected: false,
                        current_path: None,
                        history: Vec::new(),
                        pending_uploads: Vec::new(),
                        cleared: false,
                        channel_id: Some(channel_id.get()),
                        channel_name: effective_channel_name.clone(),
                        category_name: None,
                        last_active: tokio::time::Instant::now(),
                        worktree: None,
                        born_generation: super::runtime_store::process_generation(),
                    });
                session.channel_id = Some(channel_id.get());
                session.last_active = tokio::time::Instant::now();
                if session.current_path.is_none() {
                    session.current_path = recovery_adk_cwd;
                }
                if session.channel_name.is_none() {
                    session.channel_name = effective_channel_name;
                }
                restore_recovered_session_worktree(session, &state);
            }

            let finish_mailbox_on_completion =
                reregister_active_turn_from_inflight(shared, &state).await;
            consume_refused_o_restart_marker(
                shared,
                provider,
                &state,
                finish_mailbox_on_completion,
            );
            restore_admitted_native_stop_pin(shared, &state).await;

            // #4380 backstop: `reregister_active_turn_from_inflight` stamps
            // `readopted_from_inflight`, which the watcher-yield escape hatch honours
            // to resume relay for this re-adopted live turn. If that marker did NOT
            // durably persist (IoError), the recovered watcher will still yield to
            // the dead bridge and drop the remaining output silently — dead-letter it
            // so the loss is observable/recoverable instead of a silent wedge. No-op
            // on the normal path (marker present).
            #[cfg(unix)]
            if finish_mailbox_on_completion || state.restart_mode.is_none() {
                super::guard_readopt_relay_resume_or_dead_letter(shared, provider, channel_id);
            }

            let output_path = match restore_codex_rollout_output_path(provider, &state, output_path)
            {
                RestorePersistOutcome::UseOutputPath(output_path) => output_path,
                RestorePersistOutcome::SkipWatcher => continue,
            };

            // Immediately spawn watcher to avoid race condition.
            if std::fs::metadata(&output_path).is_ok() {
                let (initial_offset, current_len, truncated) =
                    recovery_watcher_start_offset_for_state(&output_path, &state);
                let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let paused = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let resume_offset = std::sync::Arc::new(std::sync::Mutex::new(None::<u64>));
                let pause_epoch = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
                let turn_delivered = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let last_heartbeat_ts_ms = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(
                    super::tmux_watcher_now_ms(),
                ));
                let handle = TmuxWatcherHandle {
                    tmux_session_name: tmux_session_name.clone(),
                    output_path: output_path.clone(),
                    paused: paused.clone(),
                    resume_offset: resume_offset.clone(),
                    cancel: cancel.clone(),
                    pause_epoch: pause_epoch.clone(),
                    turn_delivered: turn_delivered.clone(),
                    last_heartbeat_ts_ms: last_heartbeat_ts_ms.clone(),
                };
                let watcher_claimed = {
                    #[cfg(unix)]
                    {
                        let host = super::tmux::watch_host_of(
                            shared,
                            provider,
                            channel_id.get(),
                            &tmux_session_name,
                        )
                        .await;
                        let claim = super::tmux::claim_or_reuse_watcher_for_host(
                            &shared.tmux_watchers,
                            channel_id,
                            handle,
                            provider,
                            "inflight_recovery",
                            super::tmux::thread_follow_up_parent_channel_id(
                                channel_id,
                                state.logical_channel_id,
                                state.thread_id,
                            ),
                            host,
                        );
                        claim.is_ok_and(|claim| claim.should_spawn())
                    }
                    #[cfg(not(unix))]
                    {
                        let _ = handle;
                        false
                    }
                };
                if watcher_claimed {
                    shared
                        .restart
                        .recovering_channels
                        .insert(channel_id, std::time::Instant::now());
                    let ts2 = chrono::Local::now().format("%H:%M:%S");
                    if truncated {
                        tracing::info!(
                            "  [{ts2}] ↻ recovery: output truncated for #{} (saved offset {}, file len {}), restarting watcher from 0",
                            tmux_session_name,
                            state.last_offset,
                            current_len
                        );
                    }
                    tracing::info!(
                        "  [{ts2}] 👁 recovery: spawned watcher for #{} at offset {}",
                        tmux_session_name,
                        initial_offset
                    );
                    #[cfg(unix)]
                    {
                        let restored_turn = super::tmux::restored_watcher_turn_from_inflight(
                            &state,
                            &tmux_session_name,
                            finish_mailbox_on_completion,
                        );
                        shared.record_tmux_watcher_reconnect(channel_id);
                        super::task_supervisor::spawn_observed_tmux_watcher(
                            "recovery_restore_inflight_tmux_output_watcher_with_restore",
                            shared.clone(),
                            tmux_session_name.clone(),
                            cancel.clone(),
                            super::tmux::tmux_output_watcher_with_restore(
                                channel_id,
                                http.clone(),
                                shared.clone(),
                                output_path.clone(),
                                tmux_session_name.clone(),
                                initial_offset,
                                cancel,
                                paused,
                                resume_offset,
                                pause_epoch,
                                turn_delivered,
                                last_heartbeat_ts_ms,
                                restored_turn,
                            ),
                        );
                    }
                }
            }

            // Keep the inflight state until the watcher either relays the final response or
            // triggers watcher-death handoff. Clearing it here breaks the handoff path if the
            // recovered tmux session dies before producing a result.
            continue;
        }

        let Some(kickoff_identity) = kickoff_identity::recovery_kickoff_identity(&state) else {
            kickoff_identity::dispose_ownerless_row(
                http,
                shared,
                provider,
                &state,
                &tmux_session_name,
                &output_path,
            )
            .await;
            continue;
        };

        shared
            .restart
            .recovering_channels
            .insert(channel_id, std::time::Instant::now());

        let persisted_session_path = load_last_session_path(
            shared.pg_pool.as_ref(),
            &shared.token_hash,
            channel_id.get(),
        );
        let recovery_adk_cwd = match recovery_spawn_adk_cwd(&state, persisted_session_path) {
            Ok(path) => path,
            Err(error) => {
                let dispatch_id = state
                    .dispatch_id
                    .clone()
                    .or_else(|| parse_dispatch_id(&state.user_text));
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::error!("  [{ts}] {error}; main-workspace fallback blocked");
                // #3562: back-trace the recovery to a specific agent/turn.
                let recovery_turn_id = super::analytics_transcript::recovered_transcript_turn_id(
                    state.channel_id,
                    state.user_msg_id,
                    state.session_key.as_deref(),
                    state.turn_start_offset,
                    &state.started_at,
                );
                let recovery_agent_id =
                    resolve_role_binding(channel_id, state.channel_name.as_deref())
                        .map(|b| b.role_id);
                crate::services::observability::emit_recovery_fired(
                    provider.as_str(),
                    state.channel_id,
                    dispatch_id.as_deref(),
                    state.session_key.as_deref(),
                    Some(recovery_turn_id.as_str()),
                    recovery_agent_id.as_deref(),
                    "worktree_missing_main_fallback_blocked",
                );
                emit_recovery_quality_event(
                    provider,
                    state.channel_id,
                    dispatch_id.as_deref(),
                    state.session_key.as_deref(),
                    Some(recovery_turn_id.as_str()),
                    recovery_agent_id.as_deref(),
                    "worktree_missing_main_fallback_blocked",
                );
                let recovery_context = RecoveryDeliveryContext::from_state(
                    shared,
                    provider,
                    &state,
                    None,
                    shared.restart.current_generation,
                );
                let relay_ok = super::completion_delivery::observe_worktree_recovery_refusal(
                    &state,
                    relay_recovered_terminal_text_to_placeholder(
                        http,
                        shared,
                        channel_id,
                        current_msg_id,
                        &format!("❌ {error}\nmain workspace fallback blocked."),
                        recovery_context.as_ref(),
                    ),
                )
                .await
                .delivered();
                if should_advance_recovery_dispatch_after_relay(relay_ok) {
                    super::turn_bridge::fail_dispatch_with_retry(
                        shared.api_port,
                        dispatch_id.as_deref(),
                        &error,
                    )
                    .await;
                    clear_loaded_restart_report(restart_report.as_ref());
                    super::inflight::clear_inflight_state_for_reconcile(provider, &state);
                } else {
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::warn!(
                        "  [{ts}] ⚠ recovery: worktree error relay failed before dispatch failure — preserving inflight for retry"
                    );
                }
                continue;
            }
        };
        let cancel_token = Arc::new(CancelToken::from_persisted_turn_nonce(
            state.turn_nonce.clone(),
        ));
        super::turn_bridge::bind_cancel_token_tmux_runtime(
            provider,
            &cancel_token,
            &tmux_session_name,
            "recovery kickoff",
        );

        super::inflight::restore_native_stop_pin(&state, &cancel_token);

        {
            let seed = crate::services::discord::scheduled_turn::channel_session_seed(
                shared.pg_pool.as_ref(),
                &state,
            )
            .await;
            let mut data = shared.core.lock().await;
            let session = data
                .sessions
                .entry(channel_id)
                .or_insert_with(|| DiscordSession {
                    session_id: seed,
                    memento_context_loaded: false,
                    memento_reflected: false,
                    current_path: None,
                    history: Vec::new(),
                    pending_uploads: Vec::new(),
                    cleared: false,
                    channel_id: Some(channel_id.get()),
                    channel_name: channel_name.clone(),
                    category_name: None,
                    last_active: tokio::time::Instant::now(),
                    worktree: None,

                    born_generation: super::runtime_store::process_generation(),
                });
            session.channel_id = Some(channel_id.get());
            session.last_active = tokio::time::Instant::now();
            if session.current_path.is_none() {
                session.current_path = recovery_adk_cwd.clone();
            }
            if session.channel_name.is_none() {
                session.channel_name = channel_name.clone();
            }
            restore_recovered_session_worktree(session, &state);
        }

        let kickoff = mailbox_recovery_kickoff(
            shared,
            channel_id,
            cancel_token.clone(),
            kickoff_identity.request_owner,
            kickoff_identity.user_message_id,
        )
        .await;

        if !kickoff.activated_turn() {
            continue;
        }
        // Consume outgoing planned-restart authority (identity-guarded readoption)
        // before the reader publishes RuntimeReady; failed adoption stays fail-closed.
        if super::runtime::readopt_marker_eligible_real_user(&state) {
            let _ = super::runtime::mark_readopted_from_inflight(
                shared, provider, channel_id, &state, true,
            );
        }
        let adk_session_key = build_adk_session_key(shared, channel_id, provider, None).await;
        let adk_session_name = channel_name.clone();
        let adk_session_info = derive_adk_session_info(
            Some(&state.user_text),
            channel_name.as_deref(),
            recovery_adk_cwd.as_deref(),
        );
        let role_binding = resolve_role_binding(channel_id, channel_name.as_deref());
        let adk_thread_channel_id = adk_session_name
            .as_deref()
            .and_then(crate::services::discord::adk_session::parse_thread_channel_id_from_name);
        post_adk_session_status(
            adk_session_key.as_deref(),
            adk_session_name.as_deref(),
            Some(provider.as_str()),
            "working",
            provider,
            Some(&adk_session_info),
            None,
            recovery_adk_cwd.as_deref(),
            parse_dispatch_id(&state.user_text)
                .or(lookup_pending_dispatch_for_thread(shared.api_port, channel_id.get()).await)
                .as_deref(),
            adk_thread_channel_id,
            Some(channel_id),
            role_binding
                .as_ref()
                .map(|binding| binding.role_id.as_str()),
            shared.api_port,
        )
        .await;

        let (tx, rx) = mpsc::channel();
        let reader = RestoredOutput {
            provider: provider.clone(),
            runtime_kind,
            output_path: output_path.clone(),
            input_fifo_path: input_fifo_path.clone(),
            session_name: tmux_session_name.clone(),
            session_id: state.session_id.clone(),
        };
        let cancel_for_reader = cancel_token.clone();
        let start_offset = state.last_offset;
        let reader_name = tmux_session_name.clone();
        let reader_row = host_aware_restart(provider, &reader_name).then(|| state.clone());
        std::thread::spawn(move || {
            reader.stream(tx, cancel_for_reader, start_offset, move || {
                host_liveness::observe_liveness(&reader_name, reader_row.as_ref())
            });
        });
        let recovery_dispatch_id = parse_dispatch_id(&state.user_text)
            .or(lookup_pending_dispatch_for_thread(shared.api_port, channel_id.get()).await);
        let recovery_dispatch_kind =
            lookup_turn_finished_dispatch_kind(recovery_dispatch_id.as_deref()).await;
        // Backfill session_key/dispatch_id on inflight state for long-turn detection ([L]).
        let mut state = state;
        state.session_key = state.session_key.or_else(|| adk_session_key.clone());
        state.dispatch_id = state.dispatch_id.or_else(|| recovery_dispatch_id.clone());
        // #3166: read the real configured thresholds (e.g.
        // `context_compact_percent_claude`) instead of the compiled defaults
        // so the recovered turn's status panel reflects the user-set auto-compact
        // percent, matching the live launch paths (intake_turn/headless_turn).
        // This is the display ratio; Claude's launch script derives an absolute
        // `CLAUDE_CODE_AUTO_COMPACT_WINDOW` when its launch model is known.
        let recovery_compact_percent =
            super::adk_session::fetch_context_thresholds(shared.pg_pool.as_ref())
                .await
                .compact_pct_for(&provider);
        super::super::turn_presence::typing_indicator::start_restored_turn(
            shared,
            http.clone(),
            provider,
            &state,
        )
        .await;
        spawn_turn_bridge(
            shared.clone(),
            cancel_token,
            rx,
            TurnBridgeContext {
                provider: provider.clone(),
                gateway: Arc::new(DiscordGateway::new(
                    http.clone(),
                    shared.clone(),
                    provider.clone(),
                    None,
                )),
                channel_id,
                user_msg_id,
                user_text_owned: state.user_text.clone(),
                request_owner_name: String::new(),
                role_binding,
                adk_session_key,
                adk_session_name,
                adk_session_info: Some(adk_session_info),
                adk_cwd: recovery_adk_cwd.clone(),
                dispatch_id: recovery_dispatch_id,
                dispatch_kind: recovery_dispatch_kind,
                memory_recall_usage: crate::services::memory::TokenUsage::default(),
                context_window_tokens: provider.default_context_window(),
                context_compact_percent: recovery_compact_percent,
                current_msg_id,
                response_sent_offset: state.response_sent_offset,
                full_response: state.full_response.clone(),
                tmux_last_offset: Some(state.last_offset),
                new_session_id: state.session_id.clone(),
                defer_watcher_resume: false,
                reuse_status_panel_message: true,
                completion_tx: None,
                is_external_input_tui_direct: false, // #3089 A6b: recovery is not external-input
                inflight_state: state,
            },
        );
    }
    #[cfg(unix)]
    super::herdr_before_start_restart::reconfirm_codex_turn_mode(provider, &channels);
}

struct RestoredOutput {
    provider: ProviderKind,
    runtime_kind: RuntimeHandoffKind,
    output_path: String,
    input_fifo_path: Option<String>,
    session_name: String,
    session_id: Option<String>,
}

impl RestoredOutput {
    fn stream(
        self,
        tx: mpsc::Sender<StreamMessage>,
        cancel: Arc<CancelToken>,
        mut offset: u64,
        observe: impl Fn() -> SessionLiveness + Clone + Send + 'static,
    ) {
        let mut deferred = false;
        let handoff_offset = loop {
            let mut probe = crate::services::claude::host_gate::host_poll_probe(
                None,
                self.provider.clone(),
                Some(self.runtime_kind),
                &self.output_path,
            );
            let poll = observe.clone();
            probe.is_alive = Box::new(move || host_liveness::not_dead(poll()));
            let read = |sender| {
                crate::services::session_backend::read_output_file_until_result(
                    &self.output_path,
                    offset,
                    sender,
                    Some(cancel.clone()),
                    probe,
                )
            };
            let (result, held) = if deferred {
                read_holding_terminal(&tx, read)
            } else {
                (read(tx.clone()), Vec::new())
            };
            let recheck = match &result {
                Ok(ReadOutputResult::SessionDied { .. }) => true,
                Ok(ReadOutputResult::Completed { .. }) => deferred,
                _ => false,
            };
            let liveness = recheck.then(|| retry_liveness(&observe));
            // The reader consumed these frames. Forward them before resuming at
            // the committed offset or sending the confirmed-death retry marker.
            for frame in held {
                let _ = tx.send(frame);
            }
            let handoff = match result {
                Ok(ReadOutputResult::SessionDied { offset: stopped }) => {
                    offset = stopped;
                    match liveness {
                        Some(SessionLiveness::Alive) => Some(stopped),
                        Some(SessionLiveness::Missing) => {
                            let _ = tx.send(StreamMessage::Done {
                                result: "__session_died_retry__".to_string(),
                                session_id: self.session_id,
                            });
                            return;
                        }
                        _ => {
                            deferred = true;
                            std::thread::sleep(recovery_retry_backoff(3));
                            continue;
                        }
                    }
                }
                Ok(ReadOutputResult::Completed { offset }) => {
                    (!deferred || liveness == Some(SessionLiveness::Alive)).then_some(offset)
                }
                Ok(ReadOutputResult::Cancelled { offset }) => (!deferred).then_some(offset),
                Err(message) => {
                    let _ = tx.send(StreamMessage::Error {
                        message,
                        stdout: String::new(),
                        stderr: String::new(),
                        exit_code: None,
                    });
                    return;
                }
            };
            break handoff;
        };
        if let Some(offset) = handoff_offset {
            let _ = tx.send(StreamMessage::RuntimeReady {
                handoff: runtime_handoff_for_recovery(
                    self.runtime_kind,
                    self.output_path,
                    self.input_fifo_path,
                    self.session_name,
                    self.session_id,
                    offset,
                ),
            });
        }
    }
}

// After an unconfirmed death, keep terminal frames in order while the host is
// rechecked for watcher handoff. Earlier output can still reach the bridge.
fn read_holding_terminal<R>(
    tx: &mpsc::Sender<StreamMessage>,
    read: impl FnOnce(mpsc::Sender<StreamMessage>) -> R,
) -> (R, Vec<StreamMessage>) {
    let (sender, receiver) = mpsc::channel();
    std::thread::scope(|scope| {
        let forward = scope.spawn(move || {
            let mut held = Vec::new();
            for frame in receiver {
                if !held.is_empty()
                    || super::super::turn_bridge::is_done_setting_terminal_frame(&frame)
                {
                    held.push(frame);
                } else {
                    let _ = tx.send(frame);
                }
            }
            held
        });
        let result = read(sender);
        (result, forward.join().unwrap_or_default())
    })
}

#[cfg(test)]
mod tests {
    use crate::domain::lifecycle::InflightRestartMode;
    use crate::services::agent_protocol::{RuntimeHandoffKind, StreamMessage};
    use crate::services::discord::inflight::{
        self, GuardedSaveOutcome, InflightTurnIdentity, InflightTurnState, RelayOwnerKind,
    };
    use crate::services::provider::ProviderKind;

    #[test]
    fn restored_reader_rechecks_death_before_handoff_or_retry() {
        use super::{RestoredOutput, SessionLiveness};
        use crate::services::agent_protocol::RuntimeHandoff;
        use crate::services::provider::CancelToken;
        use crate::test_support::wait::{WAIT_CAP, join_within};
        use std::io::Write;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, mpsc};

        let prefix =
            b"{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"already consumed\"}\n";
        let terminal =
            b"{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"recovered output\"}\n";
        for recheck in [SessionLiveness::Alive, SessionLiveness::Unknown] {
            let transcript = tempfile::NamedTempFile::new().unwrap();
            let path = transcript.path().to_owned();
            transcript.as_file().write_all(prefix).unwrap();
            transcript.as_file().write_all(b"\n").unwrap();
            let stopped = (prefix.len() + 1) as u64;
            let (tx, rx) = mpsc::channel();
            let observations = Arc::new(AtomicUsize::new(0));
            let calls = observations.clone();
            let reader = RestoredOutput {
                provider: ProviderKind::Claude,
                runtime_kind: RuntimeHandoffKind::ClaudeTui,
                output_path: path.display().to_string(),
                input_fifo_path: None,
                session_name: "restored-reader".into(),
                session_id: None,
            };
            let task = std::thread::spawn(move || {
                reader.stream(
                    tx,
                    Arc::new(CancelToken::new()),
                    prefix.len() as u64,
                    move || match calls.fetch_add(1, Ordering::Relaxed) {
                        0 => SessionLiveness::Missing,
                        1 => {
                            if recheck == SessionLiveness::Unknown {
                                std::fs::OpenOptions::new()
                                    .append(true)
                                    .open(&path)
                                    .unwrap()
                                    .write_all(terminal)
                                    .unwrap();
                            }
                            recheck
                        }
                        _ => SessionLiveness::Alive,
                    },
                );
            });
            join_within(task, WAIT_CAP);

            let frames: Vec<_> = rx.try_iter().collect();
            let expected = match recheck {
                SessionLiveness::Unknown => stopped + terminal.len() as u64,
                _ => stopped,
            };
            let offsets: Vec<_> = frames
                .iter()
                .filter_map(|frame| match frame {
                    StreamMessage::RuntimeReady {
                        handoff: RuntimeHandoff::ClaudeTui { last_offset, .. },
                    } => Some(*last_offset),
                    _ => None,
                })
                .collect();
            assert_eq!(
                offsets,
                [expected],
                "{recheck:?}: watcher resumes at the committed offset"
            );
            let results: Vec<_> = frames
                .iter()
                .filter_map(|frame| match frame {
                    StreamMessage::Done { result, .. } => Some(result.as_str()),
                    _ => None,
                })
                .collect();
            if recheck == SessionLiveness::Unknown {
                assert_eq!(
                    results,
                    ["recovered output"],
                    "deferred read continues past the saved prefix"
                );
            } else {
                assert!(results.is_empty(), "handoff sends no retry marker");
            }
        }
    }

    #[test]
    fn restored_reader_emits_provider_error_once_after_repeated_defer() {
        use super::{RestoredOutput, SessionLiveness};
        use crate::services::provider::CancelToken;
        use crate::test_support::wait::{WAIT_CAP, join_within};
        use std::io::Write;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, mpsc};

        const ERROR_RECORD: &str =
            r#"{"type":"result","is_error":true,"result":"provider rejected the turn"}"#;
        let transcript = tempfile::NamedTempFile::new().unwrap();
        let path = transcript.path().to_owned();
        let (tx, rx) = mpsc::channel();
        let reader = RestoredOutput {
            provider: ProviderKind::Claude,
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: path.display().to_string(),
            input_fifo_path: None,
            session_name: "restored-reader-error".into(),
            session_id: None,
        };
        let task = std::thread::spawn(move || {
            let calls = Arc::new(AtomicUsize::new(0));
            let token = Arc::new(CancelToken::new());
            reader.stream(tx, token.clone(), 0, move || {
                match calls.fetch_add(1, Ordering::Relaxed) {
                    0 | 4 => SessionLiveness::Missing,
                    3 => {
                        let mut file = std::fs::OpenOptions::new()
                            .append(true)
                            .open(&path)
                            .unwrap();
                        writeln!(file, "{ERROR_RECORD}").unwrap();
                        SessionLiveness::ProbeFailed
                    }
                    1 | 2 | 5..=7 => SessionLiveness::ProbeFailed,
                    8 => {
                        token.cancelled.store(true, Ordering::Release);
                        SessionLiveness::Alive
                    }
                    _ => panic!("unexpected extra host observation"),
                }
            });
        });
        join_within(task, WAIT_CAP);

        let frames: Vec<_> = rx.try_iter().collect();
        let errors: Vec<_> = frames
            .iter()
            .filter_map(|frame| match frame {
                StreamMessage::Error {
                    message, stdout, ..
                } => Some((message.as_str(), stdout.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(errors, [("provider rejected the turn", ERROR_RECORD)]);
        assert!(!frames.iter().any(|frame| matches!(
            frame,
            StreamMessage::Done { result, .. } if result == "__session_died_retry__"
        )));
    }

    fn generic_recovery_runtime_ready(
        shared: &std::sync::Arc<super::SharedData>,
        provider: &ProviderKind,
        state: &InflightTurnState,
        runtime_state: &InflightTurnState,
        tx: &std::sync::mpsc::Sender<StreamMessage>,
    ) -> GuardedSaveOutcome {
        assert!(super::super::runtime::readopt_marker_eligible_real_user(
            state
        ));
        let outcome = super::super::runtime::mark_readopted_from_inflight(
            shared,
            provider,
            serenity::model::id::ChannelId::new(state.channel_id),
            state,
            true,
        );
        tx.send(StreamMessage::RuntimeReady {
            handoff: super::super::runtime_handoff_for_recovery(
                runtime_state.runtime_kind.expect("runtime kind"),
                runtime_state.output_path.clone().expect("output path"),
                runtime_state.input_fifo_path.clone(),
                runtime_state
                    .tmux_session_name
                    .clone()
                    .expect("tmux session"),
                runtime_state.session_id.clone(),
                runtime_state.last_offset,
            ),
        })
        .expect("publish RuntimeReady after readoption");
        assert!(
            inflight::load_inflight_state(provider, state.channel_id)
                .expect("readopted durable row")
                .restart_mode
                .is_none(),
            "the generic recovery handoff must observe consumed restart authority"
        );
        outcome
    }

    #[test]
    fn generic_recovery_consumes_restart_before_runtime_ready_and_persists_runtime_stamp() {
        let _guard = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let root = tempfile::tempdir().expect("runtime root");
        let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        let shared = super::super::make_shared_data_for_tests_with_storage(None);
        let provider = ProviderKind::Claude;
        let channel_id = 4_259_703;
        let requester = 3_900_000_000_000_047_613;
        let mut state = InflightTurnState::new(
            provider.clone(),
            channel_id,
            Some("adk-4259-generic-recovery".to_string()),
            requester,
            4_259_713,
            4_259_714,
            "generic recovery runtime handoff".to_string(),
            Some("provider-session-before-recovery".to_string()),
            Some("AgentDesk-claude-old-runtime".to_string()),
            Some("/runtime/old-transcript.jsonl".to_string()),
            None,
            128,
        );
        state.set_restart_mode(InflightRestartMode::DrainRestart);
        inflight::save_inflight_state(&state).expect("seed planned-restart row");
        let expected = InflightTurnIdentity::from_state(&state);
        let mut runtime_state = state.clone();
        runtime_state.runtime_kind = Some(RuntimeHandoffKind::ClaudeTui);
        runtime_state.output_path = Some("/runtime/recovered-transcript.jsonl".to_string());
        runtime_state.last_offset = 4_096;
        runtime_state.watcher_owner_channel_id = Some(channel_id);
        runtime_state.set_relay_owner_kind(RelayOwnerKind::Watcher);
        let (tx, rx) = std::sync::mpsc::channel();

        assert_eq!(
            generic_recovery_runtime_ready(&shared, &provider, &state, &runtime_state, &tx,),
            GuardedSaveOutcome::Saved,
        );
        assert!(matches!(
            rx.recv().expect("RuntimeReady published"),
            StreamMessage::RuntimeReady { .. }
        ));
        assert_eq!(
            inflight::stamp_runtime_handoff_if_matches_identity(
                &runtime_state,
                &expected,
                "test::generic_recovery_runtime_ready",
            ),
            GuardedSaveOutcome::Saved,
            "runtime stamp must succeed only after generic recovery consumes restart authority"
        );
        let persisted = inflight::load_inflight_state(&provider, channel_id)
            .expect("runtime-stamped recovery row");
        assert!(persisted.readopted_from_inflight);
        assert_eq!(persisted.restart_mode, None);
        assert_eq!(persisted.restart_generation, None);
        assert_eq!(persisted.runtime_kind, Some(RuntimeHandoffKind::ClaudeTui));
        assert_eq!(
            persisted.output_path.as_deref(),
            Some("/runtime/recovered-transcript.jsonl")
        );
        assert_eq!(persisted.last_offset, 4_096);
        assert_eq!(persisted.watcher_owner_channel_id, Some(channel_id));
        assert!(persisted.request_owner_user_id == requester);
        assert_eq!(
            persisted.effective_relay_owner_kind(),
            RelayOwnerKind::Watcher
        );
    }

    #[test]
    fn restore_claude_tui_without_runtime_output_uses_tmux_fallback_path() {
        let mut state = InflightTurnState::new(
            ProviderKind::Claude,
            4_997_002,
            None,
            1,
            2,
            3,
            "pending ClaudeTui recovery".to_string(),
            None,
            Some("AgentDesk-claude-4997".to_string()),
            None,
            Some("/runtime/input.fifo".to_string()),
            0,
        );
        state.runtime_kind = Some(RuntimeHandoffKind::ClaudeTui);
        let output_path = super::recovery_output_path_with_tmux_fallback(
            &state,
            "/runtime/AgentDesk-claude-4997.output".to_string(),
        );
        assert_eq!(
            output_path.as_deref(),
            Some("/runtime/AgentDesk-claude-4997.output"),
            "ClaudeTui None must take the tmux fallback instead of recovery_missing_output_path"
        );
    }

    #[test]
    fn restore_rollout_output_path_patch_preserves_concurrent_relay_fields() {
        let _guard = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let tempdir = tempfile::tempdir().expect("temp runtime root");
        let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            tempdir.path(),
        );

        let provider = ProviderKind::Codex;
        let channel_id = 4_111_002;
        let snapshot = InflightTurnState::new(
            provider.clone(),
            channel_id,
            Some("adk-cc".to_string()),
            7,
            4_111_102,
            4_111_202,
            "restore fallback rollout".to_string(),
            Some("session-4111-restore".to_string()),
            Some("AgentDesk-codex-4111-restore".to_string()),
            Some("/tmp/agentdesk-4111-old.jsonl".to_string()),
            None,
            128,
        );
        inflight::save_inflight_state(&snapshot).expect("seed restore snapshot row");
        let identity = InflightTurnIdentity::from_state(&snapshot);

        let mut concurrent = inflight::load_inflight_state(&provider, channel_id)
            .expect("seeded row for concurrent update");
        concurrent.last_watcher_relayed_offset = Some(4_096);
        concurrent.last_watcher_relayed_generation_mtime_ns = Some(12_345);
        concurrent.session_bound_delivered = true;
        concurrent.set_relay_owner_kind(RelayOwnerKind::SessionBoundRelay);
        inflight::save_inflight_state(&concurrent).expect("save concurrent relay fields");

        let outcome = inflight::persist_recovery_output_path_if_matches_identity_locked(
            &provider,
            channel_id,
            &identity,
            "/tmp/agentdesk-4111-rollout.jsonl".to_string(),
        );

        assert_eq!(outcome, GuardedSaveOutcome::Saved);
        let persisted =
            inflight::load_inflight_state(&provider, channel_id).expect("patched row must survive");
        assert_eq!(
            persisted.output_path.as_deref(),
            Some("/tmp/agentdesk-4111-rollout.jsonl")
        );
        assert_eq!(persisted.last_watcher_relayed_offset, Some(4_096));
        assert_eq!(
            persisted.last_watcher_relayed_generation_mtime_ns,
            Some(12_345)
        );
        assert!(persisted.session_bound_delivered);
        assert_eq!(
            persisted.effective_relay_owner_kind(),
            RelayOwnerKind::SessionBoundRelay
        );
    }
}

#[cfg(test)]
#[path = "restore_inflight/kickoff_identity_tests.rs"]
mod kickoff_identity_tests;
#[cfg(any(test, feature = "test-support"))]
#[path = "restore_inflight/ready_without_output_fixture_test_support.rs"]
pub mod ready_without_output_fixture_tests;

#[cfg(test)]
#[path = "restore_inflight/ready_without_output_tests.rs"]
mod ready_without_output_tests;
