use std::sync::Arc;
use std::sync::atomic::Ordering;

use poise::serenity_prelude as serenity;
use serenity::ChannelId;
#[cfg(test)]
use serenity::MessageId;

use crate::services::discord::admin_host_guard::ManagedReset;
use crate::services::discord::inflight::opt_message_id;
use crate::services::discord::mailbox_finish::legacy_restitution_refusal;
use crate::services::discord::session_identity::tmux_name_from_session_key;
use crate::services::discord::{self as discord, SharedData};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::registry_purge::MailboxRefusal;

use super::HealthRegistry;
use super::snapshot::WatcherStateSnapshot;
use super::{relay_auto_heal, stall_liveness, watcher_respawn};

mod leak_recovery_ledger;
// #5147: the process self-watchdog and its four timing constants, moved out
// of this file verbatim. `recovery.rs` recovers channels; this force-exits the
// process, and the two share no state. Public so a later change can assert the
// constants by importing them.
mod live_agent_recovery;
mod stall_watchdog_task;
pub use stall_watchdog_task::spawn_stall_watchdog;
pub(crate) mod self_watchdog;
mod stall_alert;
mod watchdog_decisions;
#[cfg(test)]
pub(in crate::services::discord) use watchdog_decisions::idle_tmux_repair_has_unrelayed_tail_answer;

pub use self_watchdog::spawn_watchdog;

use leak_recovery_ledger::{
    LeakRecoveryLedgerIdentity, leak_recovery_clear_chunk_ledger,
    leak_recovery_confirmed_chunk_count, leak_recovery_confirmed_prefix_from_ledger,
    leak_recovery_fetch_continuation_contents, leak_recovery_message_matches_chunk,
    leak_recovery_record_confirmed_chunk, leak_recovery_unrelayed_range,
    render_leak_recovery_delivery,
};
pub(crate) use watchdog_decisions::{
    STALL_WATCHDOG_INITIAL_DELAY_SECS, STALL_WATCHDOG_INTERVAL_SECS, STALL_WATCHDOG_THRESHOLD_SECS,
    completed_stale_no_answer_orphan_should_clean, inflight_completed_stale_leak_detected,
    stall_watchdog_should_force_clean,
};

mod zombie_reclaim;
pub(crate) use zombie_reclaim::release_zombie_foreground_turn_by_tmux_name;

mod stop_judgement;
mod stop_result;
use stop_judgement::host_guard_preserved;
pub(crate) use stop_judgement::{
    judge_provider_channel_stop, stop_channel_runtime, stop_judged_provider_channel,
    stop_provider_channel_runtime_with_policy,
};
#[cfg(test)]
pub use stop_result::TOKEN_SUPERSEDED_PATH;
pub use stop_result::{FinishCancelledMailboxResult, InflightDisposition, RuntimeTurnStopResult};

mod carried_turn_close;
mod channel_runtime;
mod inflight_repair;
mod runtime_lookup;
mod runtime_stop;
mod watchdog_pass;

pub use channel_runtime::{
    ProviderMailboxState, handle_rebind_inflight, resolve_tmux_session_for_cancel,
    schedule_pending_queue_drain_after_cancel, snapshot_pending_queue_state,
};
pub(crate) use channel_runtime::{
    channel_has_active_turn, clear_resume_runtime_owner_after_death,
    rebind_channel_provider_session, resume_runtime_for_channel,
    retain_resume_runtime_owner_before_teardown,
};
use channel_runtime::{owning_runtime_http_for_channel, shared_for_provider};
use inflight_repair::clear_recovered_leak_inflight;
#[cfg(test)]
use inflight_repair::clear_recovered_leak_inflight_in_root;
use runtime_lookup::find_runtime_channel_match;
pub use runtime_lookup::{
    HardStopRuntimeResult, finish_cancelled_provider_channel_mailbox,
    provider_channel_mailbox_state,
    stop_providerless_runtime_turn_preserving_watcher_strict_ownership,
    stop_runtime_turn_preserving_watcher,
};
pub use runtime_stop::force_kill_provider_channel_runtime;
use runtime_stop::stop_judged_channel_runtime;
pub(crate) use watchdog_pass::run_stall_watchdog_pass;

#[derive(Clone, Debug, Default)]
pub struct PendingQueueSnapshot {
    pub queue_depth: usize,
    pub disk_present: Option<bool>,
    // #3034: populated for diagnostics/observability; not read by the queue
    // preservation check (which only compares depth + presence).
    #[allow(dead_code)]
    pub disk_path: Option<std::path::PathBuf>,
    /// #5176: the primary Discord message id of every queued intervention, in
    /// queue order. Depth alone told operators that a cancel lost "one item"
    /// and nothing else — not which user instruction vanished, and not whether
    /// a same-depth queue had actually been swapped out underneath them. A
    /// user-message-lossless contract cannot be audited by counting.
    pub message_ids: Vec<u64>,
}

/// Drain scheduling and measured depth; unresolved runtimes and refused hydration have no depth.
#[derive(Clone, Copy, Debug, Default)]
pub struct PostCancelDrainOutcome {
    // #3034: outcome flag retained for diagnostics; callers consume
    // `queue_depth_after` as the API source of truth (see doc above).
    #[allow(dead_code)]
    pub scheduled: bool,
    pub queue_depth_after: Option<usize>,
}

impl PostCancelDrainOutcome {
    fn skipped() -> Self {
        Self::default()
    }
}

async fn apply_runtime_hard_stop_cleanup(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    finish: &discord::FinishTurnResult,
    owned_role_override: Option<ChannelId>,
    stop_source: &'static str,
    (stop_watcher, kick_queue): (bool, bool),
) -> bool {
    if let Some(token) = finish.removed_token.as_ref() {
        token.cancelled.store(true, Ordering::Relaxed);
        discord::saturating_decrement_global_active(shared);
    }

    discord::turn_finalizer::cleanup::kick_thread_parents_after_turn_release(
        shared, provider, channel_id,
    )
    .await;
    shared.restart.recovering_channels.remove(&channel_id);
    shared.turn_start_times.remove(&channel_id);

    if !finish.has_pending {
        discord::turn_finalizer::cleanup::remove_owned_role_override(
            shared,
            channel_id,
            owned_role_override,
        );
    }

    if stop_watcher && let Some((_, watcher)) = shared.tmux_watchers.remove(&channel_id) {
        watcher.cancel.store(true, Ordering::Relaxed);
    }

    let runtime_session_cleared = {
        let mut data = shared.core.lock().await;
        if let Some(session) = data.sessions.get_mut(&channel_id) {
            session.clear_provider_session();
            true
        } else {
            false
        }
    };

    if kick_queue && finish.mailbox_online && finish.has_pending {
        discord::schedule_deferred_idle_queue_kickoff(
            shared.clone(),
            provider.clone(),
            channel_id,
            stop_source,
        );
    }

    runtime_session_cleared
}

/// Best-effort runtime-side equivalent of `/clear` for an existing Discord channel session.
/// Used by auto-queue slot recycling so pooled unified-thread slots start the next group fresh
/// without killing the shared thread itself. `None` when the provider or its runtime is absent;
/// a session not confirmed on legacy tmux is refused before anything changes.
pub async fn clear_provider_channel_runtime(
    registry: &HealthRegistry,
    provider_name: &str,
    channel_id: ChannelId,
    session_key: Option<&str>,
) -> Option<ManagedReset> {
    let provider = ProviderKind::from_str(provider_name)?;

    let shared = {
        let providers = registry.providers.lock().await;
        providers
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(provider.as_str()))
            .map(|entry| entry.shared.clone())
    };
    let shared = shared?;

    let tmux_name = {
        let data = shared.core.lock().await;
        data.sessions
            .get(&channel_id)
            .and_then(|session| session.channel_name.as_ref())
            .map(|channel_name| provider.build_tmux_session_name(channel_name))
            .or_else(|| session_key.and_then(tmux_name_from_session_key))
    };
    let refusal = discord::admin_host_guard::managed_reset_refusal;
    if let Some(reason) = refusal(&shared, &provider, channel_id, true, false, session_key).await {
        return Some(ManagedReset::Refused(reason));
    }

    #[cfg(all(test, unix))]
    discord::admin_host_guard::run_before_verified_clear_recheck_for_tests(channel_id.get());
    if let Some(reason) = discord::commands::control::verified_codex_reset_refusal_for_target(
        &shared,
        &provider,
        channel_id,
        tmux_name.as_deref(),
    )
    .await
    {
        return Some(ManagedReset::Refused(reason.to_owned()));
    }

    let cleared = discord::mailbox_clear_channel(&shared, &provider, channel_id).await;
    if let Some(token) = cleared.removed_token {
        discord::turn_stop::stop_active_turn(
            &provider,
            &token,
            crate::domain::tmux_cleanup::TmuxCleanupPolicy::PreserveSession,
            "auto-queue slot clear",
        )
        .await;
        discord::saturating_decrement_global_active(&shared);
    }

    {
        let mut data = shared.core.lock().await;
        if let Some(session) = data.sessions.get_mut(&channel_id) {
            discord::settings::cleanup_channel_uploads(channel_id);
            session.clear_provider_session();
            session.history.clear();
            session.pending_uploads.clear();
            session.cleared = true;
        }
    }

    #[cfg(unix)]
    if let Some(name) = tmux_name.as_deref() {
        if provider.uses_managed_tmux_backend() {
            discord::commands::reset_managed_process_session(name);
        }
    }

    Some(ManagedReset::Applied(tmux_name))
}

pub(super) fn rebind_error_status_and_message(
    err: &discord::recovery_engine::RebindError,
) -> (&'static str, String) {
    let status = match err {
        discord::recovery_engine::RebindError::TmuxNotAlive { .. } => "404 Not Found",
        discord::recovery_engine::RebindError::InflightAlreadyExists
        | discord::recovery_engine::RebindError::InflightEpisodeChanged
        | discord::recovery_engine::RebindError::StaleOutputPath { .. }
        | discord::recovery_engine::RebindError::RuntimeBindingUnavailable { .. }
        | discord::recovery_engine::RebindError::WatcherWithheld { .. } => "409 Conflict",
        discord::recovery_engine::RebindError::ChannelIdZero
        | discord::recovery_engine::RebindError::ChannelNotBound
        | discord::recovery_engine::RebindError::ChannelNameMissing => "400 Bad Request",
        discord::recovery_engine::RebindError::Internal(_) => "500 Internal Server Error",
    };
    (status, err.to_string())
}

#[cfg(test)]
mod rebind_error_status_tests {
    use super::rebind_error_status_and_message;
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::discord::recovery_engine::RebindError;

    #[test]
    fn runtime_binding_unavailable_maps_to_conflict() {
        for (error, expected_status, fragments) in [
            (
                RebindError::RuntimeBindingUnavailable {
                    tmux_session: "AgentDesk-codex-adk-cdx".to_string(),
                    runtime_kind: RuntimeHandoffKind::CodexTui,
                },
                "409 Conflict",
                &["codex_tui", "AgentDesk-codex-adk-cdx"][..],
            ),
            (RebindError::ChannelIdZero, "400 Bad Request", &["non-zero"]),
        ] {
            let (status, message) = rebind_error_status_and_message(&error);
            assert_eq!(status, expected_status);
            for fragment in fragments {
                assert!(message.contains(fragment), "{message:?}");
            }
        }
    }
}
/// #2860 — recover a completed-stale inflight leak by delivering the generated
/// answer that never reached the user. Returns `true` only when an answer was
/// actually delivered.
///
/// SAFETY (no double-delivery) — two independent guards, both required:
///   1. Scope to the watcher-delegated-but-never-relayed signature
///      (`effective_relay_owner_kind() == Watcher` and `last_watcher_relayed_offset
///      == None`). The only delivery path that strands an answer in a *separate*
///      message — the bridge's local `SentFallbackAfterEditFailure` fallback-post
///      — lives exclusively in the bridge-owns-delivery branch
///      (`bridge_output_owner == None`), which never sets `RelayOwnerKind::Watcher`.
///      Requiring `Watcher` therefore excludes the fallback class entirely; for the
///      delegated class the bridge skipped its own delivery and the watcher (per the
///      null offset) never relayed, so the answer is provably nowhere.
///   2. A live-message probe of `current_msg_id`: recovery either starts from a
///      still-placeholder message, or derives an exact already-delivered chunk
///      prefix from the original message + same-bot continuation messages. A
///      non-placeholder body that does not match chunk 0 fails closed.
/// Recovery edits `current_msg_id` in place for chunk 0 and sends only missing
/// continuation chunks. Repeated watchdog passes resume after the confirmed
/// prefix, so partial success is retryable without duplicate chunk sends.
async fn maybe_recover_completed_stale_leak(
    registry: &HealthRegistry,
    provider: &ProviderKind,
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
) -> bool {
    // Operate on a freshly re-loaded row, not the detection-time snapshot, so any
    // relay that advanced state between detection and now is respected.
    let Some(state) = discord::inflight::load_inflight_state(provider, channel_id.get()) else {
        return false;
    };
    // Planned restart / rebind flows re-deliver the answer themselves.
    if state.restart_mode.is_some() || state.rebind_origin {
        return false;
    }
    // A silent turn intentionally suppresses assistant-text relay (mirrors the
    // bridge's `silent_turn` terminal-delivery suppression); never resurface it.
    if state.silent_turn {
        return false;
    }
    // Scope guard (1): only the watcher-delegated, never-relayed class — the exact
    // signature of the observed leaks. Excludes the bridge-local fallback-post
    // class (owner == None) that could strand the answer in a separate message.
    if state.effective_relay_owner_kind() != discord::inflight::RelayOwnerKind::Watcher
        || state.last_watcher_relayed_offset.is_some()
    {
        return false;
    }
    // We recover by editing the existing placeholder in place (bridge parity).
    // With no addressable placeholder there is nothing to safely edit.
    if state.current_msg_id == 0 {
        return false;
    }
    let Some((start, end)) =
        leak_recovery_unrelayed_range(&state.full_response, state.response_sent_offset)
    else {
        return false;
    };
    // NB: the bridge appends a turn-time `review_dispatch_warning` before
    // formatting; that guard is turn-lifecycle-only, so stale-leak recovery
    // intentionally delivers just the answer body.
    let Some(delivery_text) = render_leak_recovery_delivery(&state.full_response, start, provider)
    else {
        return false;
    };
    // `split_message` is the authoritative limit (its effective cap is below
    // Discord's 2000). For multi-chunk recovery we first consult the durable
    // per-chunk ledger. Legacy/pre-ledger retries can still derive a prefix
    // from live Discord state, then seed the ledger before continuing.
    let chunks = discord::formatting::split_message(&delivery_text);
    if chunks.is_empty() {
        return false;
    }
    // O posts this channel's TUI body; the detection above stays, Legacy resends nothing.
    // A held identity also resends nothing; only a resending pass may end a pending adoption.
    let kind = (state.channel_id == channel_id.get())
        .then_some(state.runtime_kind)
        .flatten();
    let o_holds = |owned: Result<bool, _>| {
        let held = owned != Ok(false);
        if held {
            tracing::info!(
                channel_id = channel_id.get(),
                "stale-leak recovery skipped: O owns or holds this channel's TUI body"
            );
        }
        held
    };
    if o_holds(
        crate::services::tui_o::cutover::peek_o_owns_tui_output_for_channel(channel_id.get(), kind),
    ) {
        return false;
    }
    let ledger_identity = LeakRecoveryLedgerIdentity::new(provider, &state, start, end, &chunks);
    let mut confirmed_chunks =
        leak_recovery_confirmed_prefix_from_ledger(&ledger_identity).unwrap_or(0);
    if leak_recovery_ledger::leak_recovery_tui_resend_cut(&state, confirmed_chunks < chunks.len()) {
        return false;
    }

    let Some(http) = owning_runtime_http_for_channel(registry, provider, channel_id).await else {
        return false;
    };

    let Some(current_msg_id) = opt_message_id(state.current_msg_id) else {
        tracing::warn!(
            provider = %provider.as_str(),
            channel_id = channel_id.get(),
            "leak recovery skipped because persisted current message id is zero"
        );
        return false;
    };
    let current_message = if confirmed_chunks == 0 {
        let current_bot_user_id = match http.get_current_user().await {
            Ok(user) => user.id.get(),
            Err(error) => {
                tracing::warn!(
                    "[leak-recover] failed to resolve current bot id for channel {}: {error}",
                    channel_id
                );
                return false;
            }
        };
        let current_message = match http.get_message(channel_id, current_msg_id).await {
            Ok(message) => message,
            Err(error) => {
                tracing::warn!(
                    "[leak-recover] failed to fetch placeholder message {} in channel {}: {error}",
                    current_msg_id,
                    channel_id
                );
                return false;
            }
        };
        if current_message.author.id.get() != current_bot_user_id {
            tracing::warn!(
                "[leak-recover] refusing recovery for channel {} msg {}: message author is not current bot",
                channel_id,
                current_msg_id
            );
            return false;
        }

        let continuation_messages = if chunks.len() > 1
            && leak_recovery_message_matches_chunk(&current_message.content, &chunks[0])
        {
            let Some(messages) = leak_recovery_fetch_continuation_contents(
                &http,
                channel_id,
                current_msg_id,
                current_bot_user_id,
            )
            .await
            else {
                return false;
            };
            messages
        } else {
            Vec::new()
        };

        confirmed_chunks = leak_recovery_confirmed_chunk_count(
            &current_message.content,
            continuation_messages
                .iter()
                .map(|(_, content)| content.as_str()),
            &chunks,
        )
        .unwrap_or(0);
        if confirmed_chunks > 0 {
            if let Err(error) =
                leak_recovery_record_confirmed_chunk(&ledger_identity, 0, state.current_msg_id)
            {
                tracing::warn!(
                    "[leak-recover] failed to persist confirmed chunk 1/{} for channel {}: {error}",
                    chunks.len(),
                    channel_id
                );
                return false;
            }
            let mut chunk_index = 1usize;
            for (message_id, content) in &continuation_messages {
                if chunk_index >= confirmed_chunks {
                    break;
                }
                if !leak_recovery_message_matches_chunk(content, &chunks[chunk_index]) {
                    continue;
                }
                if let Err(error) =
                    leak_recovery_record_confirmed_chunk(&ledger_identity, chunk_index, *message_id)
                {
                    tracing::warn!(
                        "[leak-recover] failed to persist confirmed chunk {}/{} for channel {}: {error}",
                        chunk_index + 1,
                        chunks.len(),
                        channel_id
                    );
                    return false;
                }
                chunk_index += 1;
            }
        }
        Some(current_message)
    } else {
        None
    };

    if confirmed_chunks == 0 {
        let Some(current_message) = current_message.as_ref() else {
            tracing::warn!(
                "[leak-recover] missing live placeholder probe for channel {} despite empty ledger",
                channel_id
            );
            return false;
        };
        if !discord::placeholder_sweeper::is_message_still_placeholder(&current_message.content) {
            let turn_id = (state.user_msg_id != 0)
                .then(|| format!("discord:{}:{}", state.channel_id, state.user_msg_id));
            crate::services::observability::emit_inflight_lifecycle_event(
                provider.as_str(),
                channel_id.get(),
                state.dispatch_id.as_deref(),
                state.session_key.as_deref(),
                turn_id.as_deref(),
                "leak_recovery_skipped_already_delivered",
                serde_json::json!({
                    "current_msg_id": state.current_msg_id,
                    "byte_len": delivery_text.len(),
                    "chunks": chunks.len(),
                }),
            );
            return false;
        }
    }
    // Claimed only here, before the first edit or post; a confirm-only pass reads the adoption.
    // The claimed send stays counted until this pass returns, past its last chunk.
    let (_legacy_send, census_reason) = if confirmed_chunks < chunks.len() {
        let claimed = crate::services::tui_o::cutover::o_owns_tui_output_for_channel_reserving(
            channel_id.get(),
            kind,
        );
        let (owned, send, reason) = match claimed {
            Ok(claimed) => (Ok(claimed.owned), claimed.send, claimed.reason),
            Err(error) => (
                Err(error),
                None,
                crate::services::tui_o::channel_policy::ClaimReason::IdentityHeld,
            ),
        };
        if o_holds(owned) {
            return false;
        }
        (send, reason)
    } else {
        (
            None,
            crate::services::tui_o::channel_policy::ClaimReason::NoClaim,
        )
    };
    let census =
        discord::outbound::body_census::BodySource::from_state(&state).reason(census_reason);
    let mut wrote_any_chunk = false;
    if confirmed_chunks == 0 {
        // Edit the original placeholder to chunk 0. If Discord commits the edit
        // but the client observes an error/crash, the next pass derives
        // `confirmed_chunks == 1` from the live message and continues with chunk
        // 1. No fallback send is used for the first chunk.
        if census
            .clone()
            .observe(
                crate::services::tui_o::cutover::BodySite::HealthRecovery,
                discord::outbound::body_census::BodyOffer::Recovered,
                discord::http::edit_channel_message(
                    http.as_ref(),
                    channel_id,
                    current_msg_id,
                    &chunks[0],
                ),
            )
            .await
            .is_err()
        {
            return false;
        }
        if let Err(error) =
            leak_recovery_record_confirmed_chunk(&ledger_identity, 0, state.current_msg_id)
        {
            tracing::warn!(
                "[leak-recover] edited chunk 1/{} on channel {} but failed to persist chunk ledger: {error}",
                chunks.len(),
                channel_id
            );
            return true;
        }
        wrote_any_chunk = true;
        confirmed_chunks = 1;
    }

    for (chunk_index, chunk) in chunks.iter().enumerate().skip(confirmed_chunks) {
        match census
            .clone()
            .observe(
                crate::services::tui_o::cutover::BodySite::HealthRecovery,
                discord::outbound::body_census::BodyOffer::Recovered,
                discord::http::send_channel_message(http.as_ref(), channel_id, chunk),
            )
            .await
        {
            Ok(message) => {
                if let Err(error) = leak_recovery_record_confirmed_chunk(
                    &ledger_identity,
                    chunk_index,
                    message.id.get(),
                ) {
                    tracing::warn!(
                        "[leak-recover] sent continuation chunk {}/{} on channel {} but failed to persist chunk ledger: {error}",
                        chunk_index + 1,
                        chunks.len(),
                        channel_id
                    );
                    return true;
                }
                wrote_any_chunk = true;
                confirmed_chunks = chunk_index + 1;
                tracing::debug!(
                    "[leak-recover] sent continuation chunk {}/{} on channel {}",
                    chunk_index + 1,
                    chunks.len(),
                    channel_id
                );
            }
            Err(error) => {
                tracing::warn!(
                    "[leak-recover] continuation chunk {}/{} failed on channel {}: {error}",
                    chunk_index + 1,
                    chunks.len(),
                    channel_id
                );
                let turn_id = (state.user_msg_id != 0)
                    .then(|| format!("discord:{}:{}", state.channel_id, state.user_msg_id));
                crate::services::observability::emit_inflight_lifecycle_event(
                    provider.as_str(),
                    channel_id.get(),
                    state.dispatch_id.as_deref(),
                    state.session_key.as_deref(),
                    turn_id.as_deref(),
                    "leak_recovery_partial_retryable",
                    serde_json::json!({
                        "failed_chunk_index": chunk_index,
                        "confirmed_chunks_before_attempt": confirmed_chunks,
                        "chunks": chunks.len(),
                    }),
                );
                return wrote_any_chunk;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }

    // If a prior attempt already delivered every chunk but crashed before
    // persisting the offset, this pass reaches here with `wrote_any_chunk=false`;
    // persist the terminal offset and emit only a confirmation event.
    if confirmed_chunks >= chunks.len() && !wrote_any_chunk {
        let turn_id = (state.user_msg_id != 0)
            .then(|| format!("discord:{}:{}", state.channel_id, state.user_msg_id));
        crate::services::observability::emit_inflight_lifecycle_event(
            provider.as_str(),
            channel_id.get(),
            state.dispatch_id.as_deref(),
            state.session_key.as_deref(),
            turn_id.as_deref(),
            "leak_recovery_confirmed_already_flushed",
            serde_json::json!({
                "chunks": chunks.len(),
                "byte_start": start,
                "byte_end": end,
            }),
        );
    }

    if confirmed_chunks < chunks.len() && !wrote_any_chunk {
        return false;
    }
    let (delivery_detail, op) = if !wrote_any_chunk {
        ("confirmed", "probe")
    } else if chunks.len() == 1 {
        ("edited", "edit")
    } else {
        ("edited+continued", "edit+send")
    };

    // Advance the offset and persist so a later pass (even after a dcserver
    // restart) treats this tail as delivered and never re-sends it. Re-load and
    // re-check identity first so we never clobber a concurrently-updated row, and
    // skip if another path already advanced past `end`.
    let offset_save_outcome =
        discord::inflight::persist_leak_recovery_response_offset_if_matches_identity_locked(
            provider,
            channel_id.get(),
            &state,
            end,
        );
    if matches!(
        offset_save_outcome,
        discord::inflight::GuardedSaveOutcome::IoError
    ) {
        tracing::warn!(
            "[leak-recover] delivered answer on channel {} but failed to persist offset",
            channel_id
        );
    }
    if let Err(error) = leak_recovery_clear_chunk_ledger(&ledger_identity) {
        tracing::warn!(
            "[leak-recover] recovered answer on channel {} but failed to clear chunk ledger: {error}",
            channel_id
        );
    }

    let turn_id = (state.user_msg_id != 0)
        .then(|| format!("discord:{}:{}", state.channel_id, state.user_msg_id));
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::warn!(
        "  [{ts}] 📤 leak recovered ({delivery_detail}): delivered {}-byte answer on channel {} (provider={})",
        end - start,
        channel_id,
        provider.as_str()
    );
    crate::services::observability::emit_inflight_lifecycle_event(
        provider.as_str(),
        channel_id.get(),
        state.dispatch_id.as_deref(),
        state.session_key.as_deref(),
        turn_id.as_deref(),
        "leak_recovered_flushed",
        serde_json::json!({
            "byte_start": start,
            "byte_end": end,
            "flushed_len": end - start,
            "delivery": delivery_detail,
        }),
    );
    crate::services::observability::emit_relay_delivery(
        provider.as_str(),
        channel_id.get(),
        state.dispatch_id.as_deref(),
        state.session_key.as_deref(),
        turn_id.as_deref(),
        Some(state.current_msg_id),
        "recovery",
        op,
        Some(start as u64),
        Some(end as u64),
        true,
        Some(delivery_detail),
    );

    // #3925: finalize the turn the SAME way normal completion does. The relay
    // broke mid-turn, so this turn's own finalizer never ran — both the inflight
    // row AND the in-memory mailbox active-turn token were left "in progress".
    // We have now delivered the completed answer out-of-band (reaching here only
    // on FULL delivery — every partial/retryable path returned earlier), so the
    // turn is genuinely done. Previously this path only advanced
    // `response_sent_offset` and returned, leaving the session pinned to a phantom
    // in-progress turn: the intake gate (`mailbox_has_live_active_turn_or_cleanup_stale_proof`)
    // kept queueing every new message with "앞선 턴 진행 중" and no completion event
    // ever fired to dequeue them → permanent dead session (#3925).
    //
    // Mirror the startup recovery branches (`recovery_engine.rs`
    // completed_during_downtime / output_completed): route the recovered terminal
    // through the single-authority finalizer (`finish_recovered_turn_mailbox` →
    // `mailbox_finish_turn` token release + gated `global_active` decrement +
    // idle-queue kickoff), then clear the inflight row under its identity guard.
    super::super::recovery_engine::finish_recovered_turn_mailbox(
        shared,
        provider,
        channel_id,
        "leak_recovery_oob_completion",
    )
    .await;
    // Identity-guarded clear so a turn that started in the narrow window after the
    // mailbox token released (the kickoff above drains the queue on a spawned task)
    // is never clobbered — the helper re-reads the fresh on-disk row under its
    // flock before deleting (#3860 RMW discipline).
    let inflight_clear_outcome = clear_recovered_leak_inflight(provider, channel_id, &state);
    crate::services::observability::emit_inflight_lifecycle_event(
        provider.as_str(),
        channel_id.get(),
        state.dispatch_id.as_deref(),
        state.session_key.as_deref(),
        turn_id.as_deref(),
        "leak_recovery_finalized_inflight",
        serde_json::json!({
            "guarded_clear_outcome": format!("{inflight_clear_outcome:?}"),
            "user_msg_id": state.user_msg_id,
            "byte_end": end,
        }),
    );
    true
}

/// #3925 — hermetic tests pinning that the OOB deadlock-manager leak recovery
/// finalizes the inflight turn-state after delivering the completed answer, so an
/// idle session stops queueing new messages forever. Uses TempDir + the `_in_root`
/// clear path (no env / SharedData), mirroring inflight.rs's own test convention.
#[cfg(test)]
mod leak_recovery_inflight_finalize_tests {
    use super::clear_recovered_leak_inflight_in_root;
    use crate::services::discord::inflight::{GuardedClearOutcome, InflightTurnState};
    use crate::services::provider::ProviderKind;
    use poise::serenity_prelude::ChannelId;

    fn leak_inflight_state(
        provider: &ProviderKind,
        channel_id: u64,
        user_msg_id: u64,
    ) -> InflightTurnState {
        serde_json::from_value(serde_json::json!({
            "version": 9,
            "provider": provider.as_str(),
            "channel_id": channel_id,
            "channel_name": "adk-cc",
            "request_owner_user_id": 7,
            "user_msg_id": user_msg_id,
            "current_msg_id": user_msg_id + 1,
            "current_msg_len": 0,
            "user_text": "prompt",
            "source": "text",
            "session_id": "session",
            "tmux_session_name": "AgentDesk-claude-adk-cc",
            "output_path": "/tmp/claude-transcript.jsonl",
            "input_fifo_path": null,
            "last_offset": 0,
            "full_response": "recovered answer body",
            "response_sent_offset": 0,
            "relay_owner_kind": "watcher",
            "started_at": "2026-01-01 00:00:00",
            "updated_at": "2026-01-01 00:00:00"
        }))
        .expect("leak inflight state")
    }

    fn seed_leak_inflight(
        root: &std::path::Path,
        provider: &ProviderKind,
        channel_id: u64,
        user_msg_id: u64,
    ) -> InflightTurnState {
        let state = leak_inflight_state(provider, channel_id, user_msg_id);
        let provider_dir = root.join(provider.as_str());
        std::fs::create_dir_all(&provider_dir).expect("create provider dir");
        let path = provider_dir.join(format!("{channel_id}.json"));
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&state).expect("serialize"),
        )
        .expect("seed inflight row");
        state
    }

    fn row_path(
        root: &std::path::Path,
        provider: &ProviderKind,
        channel_id: u64,
    ) -> std::path::PathBuf {
        root.join(provider.as_str())
            .join(format!("{channel_id}.json"))
    }

    /// The fix: after the OOB recovery delivers the completed answer, the inflight
    /// row that pinned the phantom in-progress turn is cleared, so the intake gate
    /// stops queueing new messages and the deferred kickoff can dequeue.
    #[test]
    fn oob_leak_recovery_clears_inflight_so_queue_can_drain() {
        let temp = tempfile::tempdir().expect("temp root");
        let provider = ProviderKind::Claude;
        let channel_id = 4242u64;
        let state = seed_leak_inflight(temp.path(), &provider, channel_id, 9001);
        assert!(
            row_path(temp.path(), &provider, channel_id).exists(),
            "precondition: the inflight row exists and would gate intake-queueing"
        );

        let outcome = clear_recovered_leak_inflight_in_root(
            temp.path(),
            &provider,
            ChannelId::new(channel_id),
            &state,
        );

        assert_eq!(
            outcome,
            GuardedClearOutcome::Cleared,
            "OOB recovery must finalize (clear) the inflight turn-state (#3925)"
        );
        assert!(
            !row_path(temp.path(), &provider, channel_id).exists(),
            "the phantom in-progress inflight row must be removed so the session returns to idle"
        );
    }

    /// #3860: the guarded clear must NOT clobber a NEWER turn that wrote this
    /// channel's row in the window after the mailbox token released.
    #[test]
    fn oob_leak_recovery_preserves_a_newer_turns_inflight() {
        let temp = tempfile::tempdir().expect("temp root");
        let provider = ProviderKind::Claude;
        let channel_id = 4242u64;
        // On disk: a NEWER turn's row.
        seed_leak_inflight(temp.path(), &provider, channel_id, 12345);
        // The recovered (older) turn carries a different user_msg_id.
        let recovered = leak_inflight_state(&provider, channel_id, 9001);

        let outcome = clear_recovered_leak_inflight_in_root(
            temp.path(),
            &provider,
            ChannelId::new(channel_id),
            &recovered,
        );

        assert_eq!(outcome, GuardedClearOutcome::UserMsgMismatch);
        assert!(
            row_path(temp.path(), &provider, channel_id).exists(),
            "a newer turn's inflight row must be preserved (#3860)"
        );
    }
}

/// #1446 — pure-helper tests for the stall-watchdog decision logic.
/// Always-on (`#[cfg(test)]`) because the helper has no filesystem/runtime
/// dependencies; keeping them in a removed SQLite-only gate would prevent them
/// from running in normal `cargo test --bin agentdesk` invocations.

#[cfg(test)]
mod stall_watchdog_pure_tests {
    use super::leak_recovery_ledger::{
        LeakRecoveryLedgerIdentity, leak_recovery_chunk_fingerprints,
        leak_recovery_clear_chunk_ledger, leak_recovery_confirmed_chunk_count,
        leak_recovery_confirmed_prefix_from_ledger, leak_recovery_record_confirmed_chunk,
        leak_recovery_unrelayed_range,
    };
    use super::watchdog_decisions::{
        STALL_WATCHDOG_THRESHOLD_SECS, completed_stale_no_answer_orphan_should_clean,
        force_clean_should_preserve_resume_selector, stall_watchdog_should_force_clean,
    };
    use crate::config::TestEnvVarGuard;
    use crate::services::discord::inflight::{
        self, GuardedSaveOutcome, InflightTurnState, RelayOwnerKind,
    };
    use crate::services::provider::ProviderKind;
    use chrono::TimeZone;
    use poise::serenity_prelude::ChannelId;

    fn test_ledger_identity(chunks: &[String]) -> LeakRecoveryLedgerIdentity {
        LeakRecoveryLedgerIdentity {
            provider: ProviderKind::Codex.as_str().to_string(),
            channel_id: 42,
            current_msg_id: 9001,
            user_msg_id: 7001,
            byte_start: 0,
            byte_end: 12345,
            chunk_fingerprints: leak_recovery_chunk_fingerprints(chunks),
        }
    }

    #[test]
    fn leak_range_whole_response_when_nothing_relayed() {
        for (response, offset, expected) in [
            ("hello world", 0, Some((0, 11))),
            ("hello world", 11, None),
            ("hello world", 99, None),
            ("", 0, None),
            ("hello world", 6, Some((6, 11))),
        ] {
            assert_eq!(
                leak_recovery_unrelayed_range(response, offset),
                expected,
                "offset {offset}"
            );
        }
    }

    #[test]
    fn multi_chunk_progress_derives_confirmed_prefix_from_live_messages() {
        let chunks = ["chunk-0", "chunk-1", "chunk-2"].map(str::to_string);
        for (count, first, continuations, expected) in [
            (
                3,
                "chunk-0",
                &["unrelated bot notice", "chunk-1", "chunk-2"][..],
                Some(3),
            ),
            (2, "⠋ Processing...", &[], None),
            (
                3,
                "[1/3]\nchunk-0",
                &["[2]\nchunk-1", "[+]\nchunk-2"],
                Some(3),
            ),
            (2, "note [1/2]\nchunk-0", &[], None),
            (3, "chunk-0", &["chunk-1"], Some(2)),
        ] {
            assert_eq!(
                leak_recovery_confirmed_chunk_count(
                    first,
                    continuations.iter().copied(),
                    &chunks[..count]
                ),
                expected,
                "first message {first:?}, continuations {continuations:?}"
            );
        }
    }

    #[test]
    fn chunk_ledger_survives_restart_and_resumes_tail_without_live_fetch() {
        let _guard = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let tempdir = tempfile::tempdir().expect("temp runtime root");
        let _env = TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            tempdir.path(),
        );
        let chunks: Vec<String> = (0..64).map(|index| format!("chunk-{index}")).collect();
        let identity = test_ledger_identity(&chunks);

        leak_recovery_clear_chunk_ledger(&identity).expect("clear ledger");
        for index in 0..37 {
            leak_recovery_record_confirmed_chunk(&identity, index, 10_000 + index as u64)
                .expect("record chunk");
        }

        assert_eq!(
            leak_recovery_confirmed_prefix_from_ledger(&identity),
            Some(37),
            "fresh process can resume from persisted prefix without scanning Discord messages"
        );

        leak_recovery_clear_chunk_ledger(&identity).expect("clear ledger");
        assert_eq!(leak_recovery_confirmed_prefix_from_ledger(&identity), None);
    }

    #[test]
    fn chunk_ledger_records_send_failure_boundary_without_offset_loss() {
        let _guard = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let tempdir = tempfile::tempdir().expect("temp runtime root");
        let _env = TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            tempdir.path(),
        );
        let chunks: Vec<String> = (0..5).map(|index| format!("chunk-{index}")).collect();
        let identity = test_ledger_identity(&chunks);

        leak_recovery_clear_chunk_ledger(&identity).expect("clear ledger");
        leak_recovery_record_confirmed_chunk(&identity, 0, identity.current_msg_id)
            .expect("record edited first chunk");
        leak_recovery_record_confirmed_chunk(&identity, 1, 10_001)
            .expect("record sent continuation");
        // Simulate Discord send failure on chunk 2: no record is written. A retry
        // must skip exactly chunks 0..1 and resume at the missing tail.
        assert_eq!(
            leak_recovery_confirmed_prefix_from_ledger(&identity),
            Some(2)
        );
    }

    #[test]
    fn chunk_ledger_growing_response_never_lowers_confirmed_prefix() {
        // #3031(A) regression: a late post-terminal continuation grows
        // `full_response`, moving `byte_end` and appending chunk fingerprints. The
        // already-confirmed prefix (whose fingerprints are byte-identical) must
        // remain confirmed so recovery never re-sends already-delivered chunks.
        let _guard = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let tempdir = tempfile::tempdir().expect("temp runtime root");
        let _env = TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            tempdir.path(),
        );

        let chunks = vec!["chunk-0".to_string(), "chunk-1".to_string()];
        let identity = test_ledger_identity(&chunks);
        leak_recovery_clear_chunk_ledger(&identity).expect("clear ledger");
        leak_recovery_record_confirmed_chunk(&identity, 0, identity.current_msg_id)
            .expect("record chunk 0");
        leak_recovery_record_confirmed_chunk(&identity, 1, 10_001).expect("record chunk 1");
        assert_eq!(
            leak_recovery_confirmed_prefix_from_ledger(&identity),
            Some(2)
        );

        // Response grows: the same two chunks plus two appended tail chunks. byte_end
        // and the fingerprint array both change, but the confirmed prefix is intact.
        let grown_chunks = vec![
            "chunk-0".to_string(),
            "chunk-1".to_string(),
            "chunk-2".to_string(),
            "chunk-3".to_string(),
        ];
        let grown_identity = LeakRecoveryLedgerIdentity {
            chunk_fingerprints: leak_recovery_chunk_fingerprints(&grown_chunks),
            byte_end: identity.byte_end + 16,
            ..identity.clone()
        };
        assert_eq!(
            leak_recovery_confirmed_prefix_from_ledger(&grown_identity),
            Some(2),
            "a longer full_response must NOT lower the confirmed prefix"
        );

        // Recording a further chunk against the grown identity must preserve, not
        // drop, the carried-forward prefix.
        leak_recovery_record_confirmed_chunk(&grown_identity, 2, 10_002)
            .expect("record appended chunk 2");
        assert_eq!(
            leak_recovery_confirmed_prefix_from_ledger(&grown_identity),
            Some(3),
            "appended-chunk confirmation builds on the preserved prefix"
        );
    }

    #[test]
    fn leak_recovery_offset_patch_preserves_concurrent_relay_watermark_update() {
        let _guard = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let tempdir = tempfile::tempdir().expect("temp runtime root");
        let _env = TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            tempdir.path(),
        );

        let provider = ProviderKind::Codex;
        let channel_id = ChannelId::new(4_111_001);
        let mut snapshot = InflightTurnState::new(
            provider.clone(),
            channel_id.get(),
            Some("adk-cc".to_string()),
            7,
            4_111_101,
            4_111_201,
            "recover leaked answer".to_string(),
            Some("session-4111-leak".to_string()),
            Some("AgentDesk-codex-4111-leak".to_string()),
            Some("/tmp/agentdesk-4111-leak.jsonl".to_string()),
            None,
            10,
        );
        snapshot.full_response = "already relayed plus recovered tail".to_string();
        snapshot.response_sent_offset = 7;
        inflight::save_inflight_state(&snapshot).expect("seed leak snapshot row");
        let delivered_offset = snapshot.full_response.len();

        let mut concurrent = inflight::load_inflight_state(&provider, channel_id.get())
            .expect("seeded row for concurrent update");
        concurrent.last_watcher_relayed_offset = Some(2_048);
        concurrent.last_watcher_relayed_generation_mtime_ns = Some(9_999);
        concurrent.set_relay_owner_kind(RelayOwnerKind::SessionBoundRelay);
        inflight::save_inflight_state(&concurrent).expect("save concurrent watermark update");

        let outcome = inflight::persist_leak_recovery_response_offset_if_matches_identity_locked(
            &provider,
            channel_id.get(),
            &snapshot,
            delivered_offset,
        );

        assert_eq!(outcome, GuardedSaveOutcome::Saved);
        let persisted = inflight::load_inflight_state(&provider, channel_id.get())
            .expect("patched row must survive");
        assert_eq!(persisted.response_sent_offset, delivered_offset);
        assert_eq!(persisted.last_watcher_relayed_offset, Some(2_048));
        assert_eq!(
            persisted.last_watcher_relayed_generation_mtime_ns,
            Some(9_999)
        );
        assert_eq!(
            persisted.effective_relay_owner_kind(),
            RelayOwnerKind::SessionBoundRelay
        );
    }

    /// #3629: a completed-stale, no-unrelayed-answer row is cleaned ONLY when it
    /// never committed a terminal delivery (NO_REPLY/empty orphan) AND it has a
    /// real, non-zero user_msg_id. A committed delivered-and-idle row (#3126
    /// wakeup-waiting) and any zero-id row (live recovery / newer pinned zero-id
    /// turn, codex #3629 review) must be preserved.
    #[test]
    fn completed_stale_no_answer_orphan_cleans_only_uncommitted_nonzero() {
        let real_id = 9_100_084_013_837_195_159u64;
        // NO_REPLY / empty terminal turn with a real id: orphan → clean.
        assert!(completed_stale_no_answer_orphan_should_clean(
            false, real_id
        ));
        // Delivered-and-idle turn (#3126): committed → preserve.
        assert!(!completed_stale_no_answer_orphan_should_clean(
            true, real_id
        ));
        // Zero-id rows are NEVER auto-cleaned, regardless of committed state.
        assert!(!completed_stale_no_answer_orphan_should_clean(false, 0));
        assert!(!completed_stale_no_answer_orphan_should_clean(true, 0));
    }

    /// All three signals (`attached`, `desynced`, stale `updated_at`) must
    /// be present before the watchdog cleans. A regression that drops any
    /// one of the AND-conditions is caught by these inversions.
    #[test]
    fn stall_watchdog_should_force_clean_requires_all_signals() {
        let now_unix = chrono::Utc::now().timestamp();
        let stale_unix = now_unix - (STALL_WATCHDOG_THRESHOLD_SECS as i64) - 1;
        let to_local = |unix: i64| {
            chrono::Local
                .timestamp_opt(unix, 0)
                .single()
                .expect("valid local time")
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        };
        let stale_str = to_local(stale_unix);
        let fresh_str = to_local(now_unix - 5);
        // Boot far in the past so `max(started_at, boot)` resolves to
        // `started_at` — these cases assert the pre-#3041 semantics.
        let boot_unix = stale_unix - 100;

        // Happy path: attached + desynced + stale + not-committed → clean.
        assert!(stall_watchdog_should_force_clean(
            true,
            true,
            false,
            false,
            Some(stale_str.as_str()),
            now_unix,
            STALL_WATCHDOG_THRESHOLD_SECS,
            boot_unix,
        ));

        // detached → no clean.
        assert!(!stall_watchdog_should_force_clean(
            false,
            true,
            false,
            false,
            Some(stale_str.as_str()),
            now_unix,
            STALL_WATCHDOG_THRESHOLD_SECS,
            boot_unix,
        ));

        // synced → no clean.
        assert!(!stall_watchdog_should_force_clean(
            true,
            false,
            false,
            false,
            Some(stale_str.as_str()),
            now_unix,
            STALL_WATCHDOG_THRESHOLD_SECS,
            boot_unix,
        ));

        // fresh started_at → no clean (live-turn safety net).
        assert!(!stall_watchdog_should_force_clean(
            true,
            true,
            false,
            false,
            Some(fresh_str.as_str()),
            now_unix,
            STALL_WATCHDOG_THRESHOLD_SECS,
            boot_unix,
        ));

        // missing started_at → no clean.
        assert!(!stall_watchdog_should_force_clean(
            true,
            true,
            false,
            false,
            None,
            now_unix,
            STALL_WATCHDOG_THRESHOLD_SECS,
            boot_unix,
        ));

        // unparseable started_at → no clean.
        assert!(!stall_watchdog_should_force_clean(
            true,
            true,
            false,
            false,
            Some("not-a-real-timestamp"),
            now_unix,
            STALL_WATCHDOG_THRESHOLD_SECS,
            boot_unix,
        ));

        // #3041 post-restart grace: identical stale+desynced+uncommitted
        // signature, but the process booted recently → the staleness clock
        // restarts at boot, so the row is NOT yet old enough to clean. This is
        // the watcher that simply hasn't re-synced since the restart.
        assert!(
            !stall_watchdog_should_force_clean(
                true,
                true,
                false,
                false,
                Some(stale_str.as_str()),
                now_unix,
                STALL_WATCHDOG_THRESHOLD_SECS,
                /* boot_unix_secs */ now_unix - 5,
            ),
            "a pre-restart-stale row must get a full staleness window after boot before force-clean"
        );

        // …and once that post-boot window has fully elapsed, a still-desynced
        // (genuinely hung) row IS cleaned even with the grace anchor.
        assert!(stall_watchdog_should_force_clean(
            true,
            true,
            false,
            false,
            Some(stale_str.as_str()),
            now_unix,
            STALL_WATCHDOG_THRESHOLD_SECS,
            /* boot_unix_secs */ now_unix - (STALL_WATCHDOG_THRESHOLD_SECS as i64) - 1,
        ));
    }

    #[test]
    fn stall_watchdog_capture_advancing_blocks_force_clean() {
        let now_unix = chrono::Utc::now().timestamp();
        let stale_unix = now_unix - (STALL_WATCHDOG_THRESHOLD_SECS as i64) - 1;
        let stale_str = chrono::Local
            .timestamp_opt(stale_unix, 0)
            .single()
            .expect("valid local time")
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();

        assert!(
            !stall_watchdog_should_force_clean(
                true,
                true,
                /* capture_advancing */ true,
                /* inflight_terminal_delivery_committed */ false,
                Some(stale_str.as_str()),
                now_unix,
                STALL_WATCHDOG_THRESHOLD_SECS,
                stale_unix - 100,
            ),
            "#4178: advancing capture offset means the tmux turn is alive, so the watchdog must not force-clean"
        );
    }

    /// #3656: consecutive short turns under the same session key must not
    /// inherit an old channel-level update anchor. The force-clean age is based
    /// on the current turn's `started_at`, so a freshly-started turn is not
    /// killed just because a prior turn in the same session was old.
    #[test]
    fn stall_watchdog_age_uses_current_turn_started_at() {
        let now_unix = chrono::Utc::now().timestamp();
        let fresh_started_unix = now_unix - 5;
        let fresh_started = chrono::Local
            .timestamp_opt(fresh_started_unix, 0)
            .single()
            .expect("valid local time")
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();

        assert!(
            !stall_watchdog_should_force_clean(
                true,
                true,
                false,
                false,
                Some(fresh_started.as_str()),
                now_unix,
                STALL_WATCHDOG_THRESHOLD_SECS,
                now_unix - 10_000,
            ),
            "a fresh current-turn started_at must reset the watchdog age even for the same session"
        );
    }

    /// #3126 false-positive guard: a normally-completed turn that is now idle
    /// (wakeup / loop wind-down) carries `terminal_delivery_committed == true`.
    /// Even when it reads as attached + desynced + stale — exactly the
    /// otherwise-clean signature — the watchdog must NOT force-clean it,
    /// because killing a healthy wakeup-waiting session is the regression in
    /// issue #3126.
    #[test]
    fn stall_watchdog_skips_completed_idle_wakeup_turn() {
        let now_unix = chrono::Utc::now().timestamp();
        let stale_unix = now_unix - (STALL_WATCHDOG_THRESHOLD_SECS as i64) - 1;
        let stale_str = chrono::Local
            .timestamp_opt(stale_unix, 0)
            .single()
            .expect("valid local time")
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();

        // Boot far in the past so the grace anchor is inert for this test.
        let boot_unix = stale_unix - 100;

        // Same attached+desynced+stale signature as the happy path, but the
        // turn already committed its terminal response → completed-then-idle.
        assert!(
            !stall_watchdog_should_force_clean(
                true,
                true,
                /* capture_advancing */ false,
                /* inflight_terminal_delivery_committed */ true,
                Some(stale_str.as_str()),
                now_unix,
                STALL_WATCHDOG_THRESHOLD_SECS,
                boot_unix,
            ),
            "completed-then-idle (wakeup-waiting) session must not be force-cleaned"
        );

        // Control: the identical signature with an uncommitted (still hung)
        // turn IS force-cleaned, proving the guard is the only difference.
        assert!(stall_watchdog_should_force_clean(
            true,
            true,
            /* capture_advancing */ false,
            /* inflight_terminal_delivery_committed */ false,
            Some(stale_str.as_str()),
            now_unix,
            STALL_WATCHDOG_THRESHOLD_SECS,
            boot_unix,
        ));
    }

    /// #3041 B: resume-selector preserve/discard classifier.
    #[test]
    fn force_clean_resume_selector_preserve_vs_discard() {
        // Unknown selector → never preserve.
        assert!(!force_clean_should_preserve_resume_selector(
            None,
            Some("host:sess"),
            true,
            Some(true),
        ));
        assert!(!force_clean_should_preserve_resume_selector(
            Some("sid"),
            None,
            true,
            Some(true),
        ));
        // Blank selector strings count as unknown.
        assert!(!force_clean_should_preserve_resume_selector(
            Some("   "),
            Some("host:sess"),
            true,
            Some(true),
        ));

        // Committed turn → preserve even if the pane already exited.
        assert!(force_clean_should_preserve_resume_selector(
            Some("sid"),
            Some("host:sess"),
            /* terminal_delivery_committed */ true,
            /* tmux_session_alive */ Some(false),
        ));

        // Live pane, not yet committed (interrupted but healthy) → preserve.
        assert!(force_clean_should_preserve_resume_selector(
            Some("sid"),
            Some("host:sess"),
            false,
            Some(true),
        ));

        // Genuine hang signature: pane dead AND never committed → discard.
        assert!(!force_clean_should_preserve_resume_selector(
            Some("sid"),
            Some("host:sess"),
            false,
            Some(false),
        ));
        // Pane liveness unknown AND never committed → discard (no evidence).
        assert!(!force_clean_should_preserve_resume_selector(
            Some("sid"),
            Some("host:sess"),
            false,
            None,
        ));
    }
}

#[cfg(all(test, unix))]
mod stale_sweep_witness_support {
    use std::os::unix::fs::MetadataExt;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64};

    use serenity::all::ChannelId;

    use super::super::super::tmux_watcher_registry::{TmuxWatcherHandle, tmux_watcher_now_ms};
    use super::super::HealthRegistry;
    use super::super::reachability::discovery::TranscriptFileId;
    use super::super::reachability::ledger::{
        LedgerIncarnation, LedgerObligation, ReachabilityLedger, bootstrap_ledger_at, ledger_path,
        read_ledger_at, write_ledger_at,
    };
    use crate::services::provider::ProviderKind;

    /// Test-only production-path fixture for a stale-sweep warrant verdict.
    ///
    /// Fields drop in declaration order. Keep `env_guard`, `temp_dir`, then
    /// `env_lock` in that order so the environment is restored, the isolated root
    /// is removed, and the shared environment lock E is released last.
    pub(crate) struct StaleSweepWarrantFixture {
        registry: HealthRegistry,
        session_key: String,
        ledger_path: std::path::PathBuf,
        _env_guard: crate::config::TestEnvVarGuard,
        _temp_dir: tempfile::TempDir,
        _env_lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
    }

    impl StaleSweepWarrantFixture {
        pub(crate) async fn transport_unknown(channel_id: u64) -> Result<Self, String> {
            let env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
            let temp_dir = tempfile::TempDir::new().map_err(|error| error.to_string())?;
            let env_guard = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_ROOT_DIR",
                temp_dir.path(),
            );

            let registry = HealthRegistry::new();
            let shared = crate::services::discord::make_shared_data_for_tests();
            registry
                .register(ProviderKind::Claude.as_str().to_string(), shared.clone())
                .await;

            let transcript_path = temp_dir.path().join("transcript.jsonl");
            std::fs::write(&transcript_path, b"{}\n").map_err(|error| error.to_string())?;
            let tmux_session_name = format!("AgentDesk-claude-{channel_id}");
            shared.tmux_watchers.insert(
                ChannelId::new(channel_id),
                TmuxWatcherHandle {
                    tmux_session_name: tmux_session_name.clone(),
                    output_path: transcript_path.to_string_lossy().to_string(),
                    paused: Arc::new(AtomicBool::new(false)),
                    resume_offset: Arc::new(std::sync::Mutex::new(None)),
                    cancel: Arc::new(AtomicBool::new(false)),
                    pause_epoch: Arc::new(AtomicU64::new(0)),
                    turn_delivered: Arc::new(AtomicBool::new(false)),
                    last_heartbeat_ts_ms: Arc::new(AtomicI64::new(tmux_watcher_now_ms())),
                },
            );

            let path = ledger_path(&ProviderKind::Claude, channel_id)
                .ok_or_else(|| "ledger path unavailable".to_string())?;
            let metadata =
                std::fs::metadata(&transcript_path).map_err(|error| error.to_string())?;
            let incarnation = LedgerIncarnation::new(
                tmux_session_name.clone(),
                0,
                None,
                TranscriptFileId {
                    dev: metadata.dev(),
                    ino: metadata.ino(),
                },
            );
            bootstrap_ledger_at(&path, incarnation.clone(), 0)?;
            let now = chrono::Utc::now().timestamp();
            let first_observed_at_epoch_ms = now
                .checked_sub(700)
                .and_then(|seconds| seconds.checked_mul(1_000))
                .and_then(|millis| u64::try_from(millis).ok())
                .ok_or_else(|| "fixture timestamp underflow".to_string())?;
            write_ledger_at(
                &path,
                &ReachabilityLedger {
                    schema_version: 1,
                    incarnation,
                    cursor_offset: metadata.len(),
                    bootstrap_offset: 0,
                    last_observed_len: 0,
                    obligations: vec![LedgerObligation {
                        start: 0,
                        end: 1,
                        first_observed_at_epoch_ms,
                    }],
                    counters: Default::default(),
                },
            )?;

            let fixture = Self {
                registry,
                session_key: format!("host:{tmux_session_name}"),
                ledger_path: path,
                _env_guard: env_guard,
                _temp_dir: temp_dir,
                _env_lock: env_lock,
            };
            let snapshot = fixture
                .registry
                .snapshot_watcher_state_for_provider(&ProviderKind::Claude, channel_id)
                .await
                .ok_or_else(|| "fixture did not publish a watcher-state snapshot".to_string())?;
            super::stall_watchdog_auto_heal_tests::verify_reachability_fixture(
                &snapshot, true, false,
            )?;
            Ok(fixture)
        }

        pub(crate) fn flip_to_reachable(&self) -> Result<(), String> {
            let mut ledger = read_ledger_at(&self.ledger_path)
                .ok_or_else(|| "fixture ledger unreadable".to_string())?;
            ledger.obligations.clear();
            write_ledger_at(&self.ledger_path, &ledger)
        }

        pub(crate) fn registry(&self) -> &HealthRegistry {
            &self.registry
        }

        pub(crate) fn session_key(&self) -> &str {
            &self.session_key
        }
    }
}

#[cfg(all(test, unix))]
pub(crate) use stale_sweep_witness_support::StaleSweepWarrantFixture;

#[cfg(test)]
mod stall_watchdog_auto_heal_tests {
    use super::super::HealthRegistry;
    use crate::config::TestEnvVarGuard;
    #[cfg(unix)]
    use crate::services::discord::health::reachability::verdict::{
        ReachabilityVerdict, TransportUnknownEvidence,
    };
    use crate::services::provider::{CancelToken, ProviderKind};
    use poise::serenity_prelude::{ChannelId, MessageId, UserId};
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64};

    #[cfg(unix)]
    pub(super) fn verify_reachability_fixture(
        snapshot: &super::WatcherStateSnapshot,
        expect_transport_unknown: bool,
        require_placeholder_evidence: bool,
    ) -> Result<(), String> {
        let produced_verdict = snapshot
            .reachability_observation()
            .map(|(verdict, _)| verdict)
            .ok_or_else(|| {
                "production snapshot did not publish a reachability verdict".to_string()
            })?;
        if expect_transport_unknown {
            if let ReachabilityVerdict::TransportUnknown { evidence, .. } = produced_verdict {
                if !require_placeholder_evidence
                    || evidence == &TransportUnknownEvidence::PlaceholderPresent
                {
                    Ok(())
                } else {
                    Err(format!(
                        "an active mailbox must turn the unsatisfied obligation into placeholder evidence: {produced_verdict:?}"
                    ))
                }
            } else {
                Err(format!(
                    "the fixture must produce transport-unknown evidence: {produced_verdict:?}"
                ))
            }
        } else if produced_verdict == &ReachabilityVerdict::Reachable {
            Ok(())
        } else {
            Err(format!(
                "the control fixture must produce the healthy endpoint: {produced_verdict:?}"
            ))
        }
    }

    fn watcher_handle(
        tmux_session_name: &str,
        output_path: &std::path::Path,
        cancel: Arc<AtomicBool>,
    ) -> crate::services::discord::TmuxWatcherHandle {
        crate::services::discord::TmuxWatcherHandle {
            tmux_session_name: tmux_session_name.to_string(),
            output_path: output_path.to_string_lossy().to_string(),
            paused: Arc::new(AtomicBool::new(false)),
            resume_offset: Arc::new(std::sync::Mutex::new(None)),
            cancel,
            pause_epoch: Arc::new(AtomicU64::new(0)),
            turn_delivered: Arc::new(AtomicBool::new(false)),
            last_heartbeat_ts_ms: Arc::new(AtomicI64::new(0)),
        }
    }

    pub(super) fn seed_idle_inflight(
        provider: &ProviderKind,
        channel: ChannelId,
        user_msg_id: u64,
        tmux: &str,
        output_path: &std::path::Path,
        last_offset: u64,
        session_id: &str,
    ) -> crate::services::discord::inflight::InflightTurnState {
        let mut state = crate::services::discord::inflight::InflightTurnState::new(
            provider.clone(),
            channel.get(),
            None,
            1,
            user_msg_id,
            user_msg_id + 1,
            "idle tmux stale repair".to_string(),
            Some(session_id.to_string()),
            Some(tmux.to_string()),
            Some(output_path.to_string_lossy().to_string()),
            None,
            last_offset,
        );
        state.set_relay_owner_kind(crate::services::discord::inflight::RelayOwnerKind::Watcher);
        crate::services::discord::inflight::save_inflight_state(&state)
            .expect("seed idle inflight row");
        state
    }

    async fn seed_active_mailbox_and_session(
        shared: &Arc<crate::services::discord::SharedData>,
        channel: ChannelId,
        user_msg: MessageId,
    ) -> Arc<CancelToken> {
        let token = Arc::new(CancelToken::new());
        assert!(
            super::super::super::mailbox_try_start_turn(
                shared,
                channel,
                token.clone(),
                UserId::new(7),
                user_msg,
            )
            .await
        );
        shared.restart.global_active.store(1, Ordering::Relaxed);
        seed_runtime_session(shared, channel).await;
        token
    }

    pub(super) async fn seed_runtime_session(
        shared: &Arc<crate::services::discord::SharedData>,
        channel: ChannelId,
    ) {
        shared.core.lock().await.sessions.insert(
            channel,
            super::super::super::DiscordSession {
                session_id: Some("runtime-provider-session".to_string()),
                memento_context_loaded: true,
                memento_reflected: false,
                current_path: None,
                history: Vec::new(),
                pending_uploads: Vec::new(),
                cleared: false,
                channel_id: Some(channel.get()),
                channel_name: None,
                category_name: None,
                last_active: tokio::time::Instant::now(),
                worktree: None,
                born_generation: crate::services::discord::runtime_store::process_generation(),
            },
        );
    }

    async fn assert_mailbox_and_session_preserved(
        shared: &Arc<crate::services::discord::SharedData>,
        channel: ChannelId,
        user_msg: MessageId,
        token: &Arc<CancelToken>,
    ) {
        let snapshot = super::super::super::mailbox_snapshot(shared, channel).await;
        assert_eq!(snapshot.active_user_message_id, Some(user_msg));
        assert!(!token.cancelled.load(Ordering::Relaxed));
        let session_id = shared
            .core
            .lock()
            .await
            .sessions
            .get(&channel)
            .and_then(|session| session.session_id.clone());
        assert_eq!(session_id.as_deref(), Some("runtime-provider-session"));
    }

    async fn assert_branch4_turn_authorities_preserved(
        shared: &Arc<crate::services::discord::SharedData>,
        channel: ChannelId,
        user_msg: MessageId,
        token: &Arc<CancelToken>,
        watcher_cancel: &Arc<AtomicBool>,
        turn_view_ops_before: usize,
    ) {
        assert_mailbox_and_session_preserved(shared, channel, user_msg, token).await;
        assert_eq!(
            shared.restart.global_active.load(Ordering::Relaxed),
            1,
            "branch 4 must not decrement global active"
        );
        assert!(
            shared.tmux_watchers.contains_key(&channel),
            "branch 4 must not remove the watcher"
        );
        assert!(
            !watcher_cancel.load(Ordering::Relaxed),
            "branch 4 must not cancel the watcher"
        );
        assert_eq!(
            shared.turn_view_reconciler.ops().len(),
            turn_view_ops_before,
            "branch 4 must not mutate the turn view"
        );
    }

    /// Productive long turns keep their authority without age-triggered paging.
    #[tokio::test(flavor = "current_thread")]
    async fn long_active_turn_preserves_authority_without_paging_pg() {
        // Lock hierarchy `W -> E -> P`: the watcher-absence test lock, then the env
        // lock, then the postgres lifecycle lock that `try_create` parks in `pg_db`.
        let _absence = super::watcher_respawn::lock_watcher_absence_for_test().await;
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let tempdir = tempfile::tempdir().expect("runtime root tempdir");
        let _env = TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            tempdir.path(),
        );
        let Some(pg_db) = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
            "agentdesk_stall_watchdog_long_active_turn",
            "stall watchdog long-active-turn paging tests",
        )
        .await
        else {
            return;
        };
        let pool = pg_db.connect_and_migrate().await;
        let provider = ProviderKind::Codex;
        let mut registry = HealthRegistry::new();
        registry.started_at_unix = chrono::Utc::now().timestamp() - (8 * 3600) - 60;
        let shared =
            super::super::super::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        registry
            .register(provider.as_str().to_string(), shared.clone())
            .await;
        let channel = ChannelId::new(1_479_662_682_909_966_493);
        let user_msg = MessageId::new(1_504_813_049_431_724_054);
        let tmux = "AgentDesk-codex-dm-900000000004865321";
        let output = tempdir.path().join("long-active-turn-live.jsonl");
        std::fs::write(&output, "fresh producer output\n")
            .expect("write fresh producer output fixture");
        let token = seed_active_mailbox_and_session(&shared, channel, user_msg).await;
        let mut state = seed_idle_inflight(
            &provider,
            channel,
            user_msg.get(),
            tmux,
            &output,
            0,
            "long-active-turn-session",
        );
        let backstop_at = (chrono::Local::now() - chrono::Duration::seconds((8 * 3600) + 60))
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();
        state.started_at = backstop_at.clone();
        state.updated_at = backstop_at;
        state.request_owner_user_id = 900_000_000_004_865_321;
        state.session_key = Some(
            crate::services::discord::adk_session::build_namespaced_session_key(
                "test-token-hash",
                &provider,
                tmux,
            ),
        );
        crate::services::discord::inflight::save_inflight_state(&state)
            .expect("save long-active-turn inflight");
        let watcher_cancel = Arc::new(AtomicBool::new(false));
        shared.tmux_watchers.insert(
            channel,
            watcher_handle(tmux, &output, watcher_cancel.clone()),
        );
        let turn_view_ops_before = shared.turn_view_reconciler.ops().len();

        // Prime the cross-tick pane-capture guard, then prove the pane advances
        // before the production pass. This is the exact path that bypassed the
        // old destructive `should_clean` gate before alert eligibility was
        // separated from cleanup eligibility.
        let initial_snapshot = registry
            .snapshot_watcher_state_for_shared(&provider, shared.clone(), channel.get())
            .await
            .expect("initial long-active-turn watcher snapshot");
        let observation_time = chrono::Utc::now().timestamp();
        assert!(
            !super::super::liveness_authority::observe_capture_coordinate(
                &provider,
                channel,
                &initial_snapshot,
                observation_time,
                1,
            )
            .advancing,
            "first capture observation only establishes the baseline"
        );
        std::fs::write(&output, "fresh producer output\nstill advancing\n")
            .expect("advance producer capture fixture");
        let advanced_snapshot = registry
            .snapshot_watcher_state_for_shared(&provider, shared.clone(), channel.get())
            .await
            .expect("advanced long-active-turn watcher snapshot");
        assert!(
            super::super::liveness_authority::observe_capture_coordinate(
                &provider,
                channel,
                &advanced_snapshot,
                observation_time + 1,
                2,
            )
            .advancing,
            "fixture must prove cross-tick capture advancement"
        );

        for pass in 1..=2 {
            let cleaned = super::run_stall_watchdog_pass(&registry, &provider).await;
            assert_eq!(cleaned, 0, "pass {pass} must not clean at the backstop");
            assert_branch4_turn_authorities_preserved(
                &shared,
                channel,
                user_msg,
                &token,
                &watcher_cancel,
                turn_view_ops_before,
            )
            .await;
        }

        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT target, session_key, content
               FROM message_outbox
              WHERE source = 'stall_watchdog'",
        )
        .fetch_all(&pool)
        .await
        .expect("load long-active-turn alert row");
        assert!(rows.is_empty(), "productive long turns must not be paged");
    }

    /// #4615: a pre-backstop genuine stall with flat, never-advanced capture
    /// and no stateless evidence must page once. Replacing
    /// `capture_assessment.advancing` with `true` makes the row-count assertion
    /// fail because the page is incorrectly suppressed.
    #[tokio::test(flavor = "current_thread")]
    async fn pre_backstop_flat_capture_pages_genuine_stall_pg() {
        use crate::services::message_outbox::delivery_bot_for_target_session;
        // Lock hierarchy `W -> E -> P`: the watcher-absence test lock, then the env
        // lock, then the postgres lifecycle lock that `try_create` parks in `pg_db`.
        let _absence = super::watcher_respawn::lock_watcher_absence_for_test().await;
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let tempdir = tempfile::tempdir().expect("runtime root tempdir");
        let _env = TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            tempdir.path(),
        );
        let Some(pg_db) = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
            "agentdesk_stall_watchdog_genuine_stall",
            "stall watchdog genuine-stall paging tests",
        )
        .await
        else {
            return;
        };
        let pool = pg_db.connect_and_migrate().await;
        let provider = ProviderKind::Codex;
        let mut registry = HealthRegistry::new();
        registry.started_at_unix =
            chrono::Utc::now().timestamp() - super::STALL_WATCHDOG_THRESHOLD_SECS as i64 - 60;
        let shared =
            super::super::super::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        registry
            .register(provider.as_str().to_string(), shared.clone())
            .await;
        let channel = ChannelId::new(1_479_662_682_909_966_492);
        let user_msg = MessageId::new(1_504_813_049_431_724_053);
        let tmux = "AgentDesk-codex-dm-900000000004865321";
        let output = tempdir.path().join("genuinely-stalled.jsonl");
        std::fs::write(&output, "partial stale output\n").expect("write stale output fixture");
        let stale_unix = chrono::Utc::now().timestamp() - 5 * 60 * 60;
        filetime::set_file_mtime(&output, filetime::FileTime::from_unix_time(stale_unix, 0))
            .expect("age transcript beyond every liveness window");
        let token = seed_active_mailbox_and_session(&shared, channel, user_msg).await;
        let mut state = seed_idle_inflight(
            &provider,
            channel,
            user_msg.get(),
            tmux,
            &output,
            0,
            "genuinely-stalled-session",
        );
        let stale_at = (chrono::Local::now() - chrono::Duration::minutes(30))
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();
        state.started_at = stale_at.clone();
        state.updated_at = stale_at;
        state.request_owner_user_id = 900_000_000_004_865_321;
        state.session_key = Some(
            crate::services::discord::adk_session::build_namespaced_session_key(
                "test-token-hash",
                &provider,
                tmux,
            ),
        );
        crate::services::discord::inflight::save_inflight_state(&state)
            .expect("save genuinely stalled inflight");
        let watcher_cancel = Arc::new(AtomicBool::new(false));
        shared.tmux_watchers.insert(
            channel,
            watcher_handle(tmux, &output, watcher_cancel.clone()),
        );
        let turn_view_ops_before = shared.turn_view_reconciler.ops().len();
        for pass in 1..=2 {
            let cleaned = super::run_stall_watchdog_pass(&registry, &provider).await;
            assert_eq!(cleaned, 0, "pass {pass} must never force-clean branch 4");
            assert_branch4_turn_authorities_preserved(
                &shared,
                channel,
                user_msg,
                &token,
                &watcher_cancel,
                turn_view_ops_before,
            )
            .await;
            assert!(
                crate::services::discord::inflight::load_inflight_state(&provider, channel.get(),)
                    .is_some(),
                "pass {pass} must preserve inflight"
            );
        }

        let rows: Vec<(String, String, String, String, String, String, String)> = sqlx::query_as(
            "SELECT target, bot, source, reason_code, session_key, content, session_notice->>'content'
               FROM message_outbox
              WHERE source = 'stall_watchdog'",
        )
        .fetch_all(&pool)
        .await
        .expect("load genuine-stall alert row");
        assert_eq!(rows.len(), 1, "cooldown must suppress the second page");
        let row = &rows[0];
        assert_eq!(row.0, format!("channel:{}", channel.get()));
        assert_eq!(row.1, "notify");
        assert_eq!(row.2, "stall_watchdog");
        assert_eq!(row.3, "stall_watchdog_suspected_stall");
        assert!(row.5.contains("<@900000000004865321>"));
        assert!(
            row.6.contains("<@900000000004865321>") && !row.6.contains("‹@"),
            "genuine stall display must preserve the requester user mention without escaping"
        );
        let delivery_bot = delivery_bot_for_target_session(&row.0, &row.1, Some(&row.4));
        assert_eq!(delivery_bot.as_ref(), "codex");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn native_turn_skips_stall_watchdog_legacy_reattach() {
        use crate::services::agent_protocol::RuntimeHandoffKind;
        use crate::services::discord::health::test_support::queued;
        use crate::services::discord::health::unread_tail_seed::{UnreadTailSeed, UnreadTailShape};
        use crate::services::discord::{self, inflight};
        use crate::services::turn_orchestrator::queue_holds_source;

        let _absence = super::watcher_respawn::lock_watcher_absence_for_test().await;
        for (id, provider, kind) in [
            (
                7_651_150,
                ProviderKind::Claude,
                RuntimeHandoffKind::ClaudeTui,
            ),
            (7_651_151, ProviderKind::Codex, RuntimeHandoffKind::CodexTui),
        ] {
            let Some(mut seed) = UnreadTailSeed::start_for(
                id,
                UnreadTailShape::MeasuredBacklog,
                provider,
                Some(kind),
            )
            .await
            else {
                return;
            };
            Arc::get_mut(&mut seed.registry)
                .unwrap()
                .age_for_tests(3600);
            let (shared, provider, channel) = (&seed.shared, &seed.provider, seed.channel);
            let read = || inflight::load_inflight_state_read_only(provider, id).unwrap();
            let before = read();
            assert!(before.is_confirmed_claude_or_codex_tui(id));
            let cancel = Arc::new(AtomicBool::new(false));
            let watcher = watcher_handle(
                &seed.tmux_session,
                std::path::Path::new(before.output_path.as_ref().unwrap()),
                cancel.clone(),
            );
            watcher
                .last_heartbeat_ts_ms
                .store(discord::tmux_watcher_now_ms(), Ordering::Relaxed);
            shared.tmux_watchers.insert(channel, watcher);
            let next = MessageId::new(id + 3);
            let enqueued = discord::mailbox_enqueue_intervention(
                shared,
                provider,
                channel,
                queued(next.get()),
            )
            .await;
            assert!(enqueued.enqueued && enqueued.persistence_error.is_none());

            assert_eq!(
                super::run_stall_watchdog_pass(&seed.registry, provider).await,
                0
            );
            let survivor = read();
            assert_eq!(survivor.user_msg_id, before.user_msg_id);
            assert!(!survivor.readopted_from_inflight);
            assert!(seed.turn_kept());
            assert!(!cancel.load(Ordering::Relaxed));
            assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 1);
            let mailbox = discord::mailbox_snapshot(shared, channel).await;
            assert_eq!(
                mailbox.active_user_message_id,
                Some(MessageId::new(before.user_msg_id))
            );
            assert!(mailbox.cancel_token.is_some());
            assert!(queue_holds_source(provider, &shared.token_hash, channel, next).unwrap());
        }
    }
}

#[cfg(test)]
mod hard_stop_completion_event_tests {
    use std::future::Future;
    use std::io::{self, Write};
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use poise::serenity_prelude::{ChannelId, MessageId, UserId};
    use tracing_subscriber::fmt::MakeWriter;

    use super::super::HealthRegistry;
    use super::HardStopRuntimeResult;
    use crate::config::TestEnvVarGuard;
    use crate::services::provider::{CancelToken, ProviderKind};
    use crate::services::turn_orchestrator::{Intervention, InterventionMode};

    #[derive(Clone)]
    struct CapturingWriter {
        buffer: Arc<Mutex<Vec<u8>>>,
    }

    impl Write for CapturingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.buffer
                .lock()
                .expect("log buffer lock")
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for CapturingWriter {
        type Writer = CapturingWriter;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    pub(super) async fn capture_warns_async<F, Fut, T>(f: F) -> (T, String)
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let writer = CapturingWriter {
            buffer: buffer.clone(),
        };
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .without_time()
            .with_writer(writer)
            .finish();
        crate::logging::test_capture::pin_callsite_interest();
        let guard = tracing::subscriber::set_default(subscriber);
        let result = f().await;
        drop(guard);
        (
            result,
            String::from_utf8_lossy(&buffer.lock().expect("log buffer lock").clone()).into_owned(),
        )
    }

    fn intervention(id: u64, text: &str) -> Intervention {
        Intervention {
            author_id: UserId::new(id),
            author_is_bot: false,
            message_id: MessageId::new(id),
            queued_generation: crate::services::discord::runtime_store::process_generation(),
            source_message_ids: vec![MessageId::new(id)],
            source_message_queued_generations: Vec::new(),
            source_text_segments: Vec::new(),
            text: text.to_string(),
            mode: InterventionMode::Soft,
            created_at: std::time::Instant::now(),
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: false,
            pending_uploads: Vec::new(),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn providerless_hard_stop_with_runtime_publishes_completion_event_for_pending_queue() {
        let tempdir = tempfile::tempdir().expect("runtime root tempdir");
        let _env = TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", tempdir.path());
        let provider = ProviderKind::Claude;
        let registry = HealthRegistry::new();
        let shared = super::super::super::make_shared_data_for_tests();
        let channel = ChannelId::new(4_048_230);
        shared
            .mailbox(channel)
            .replace_queue(
                vec![intervention(4_048_231, "pending after hard stop")],
                super::super::super::queue_persistence_context(&shared, &provider, channel),
            )
            .await;
        assert!(
            super::super::super::mailbox_try_start_turn(
                &shared,
                channel,
                Arc::new(CancelToken::new()),
                UserId::new(4_048_232),
                MessageId::new(4_048_232),
            )
            .await
        );
        registry
            .register(provider.as_str().to_string(), shared.clone())
            .await;
        let mut rx =
            super::super::super::turn_completion_events::subscribe_turn_completion_events(&shared);

        let result = super::stop_runtime_turn_preserving_watcher(
            Some(&registry),
            None,
            Some(channel.get()),
            None,
            "hard_stop_completion_event_test",
        )
        .await;

        assert!(result.had_active_turn);
        assert!(result.has_pending_queue);
        let event = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
            .await
            .expect("completion event receive should not time out")
            .expect("completion event bus should remain open");
        assert_eq!(event.channel_id, channel);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn provider_known_cancelled_finish_prefers_mailbox_owner_over_stale_sibling_session() {
        let tempdir = tempfile::tempdir().expect("runtime root tempdir");
        let _env = TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", tempdir.path());
        let provider = ProviderKind::Claude;
        let registry = HealthRegistry::new();
        let first = super::super::super::make_shared_data_for_tests();
        let second = super::super::super::make_shared_data_for_tests();
        let channel = ChannelId::new(4_048_248);
        let token = Arc::new(CancelToken::new());

        second
            .mailbox(channel)
            .replace_queue(
                vec![intervention(4_048_249, "pending after cancelled finish")],
                super::super::super::queue_persistence_context(&second, &provider, channel),
            )
            .await;
        assert!(
            super::super::super::mailbox_try_start_turn(
                &second,
                channel,
                token.clone(),
                UserId::new(4_048_249),
                MessageId::new(4_048_250),
            )
            .await
        );
        token.cancelled.store(true, Ordering::Relaxed);
        first.restart.global_active.store(1, Ordering::Relaxed);
        second.restart.global_active.store(1, Ordering::Relaxed);
        // Mutation guard for #4535 review finding 1: the first sibling's stale
        // session must remain fallback evidence, not beat the later mailbox owner.
        super::stall_watchdog_auto_heal_tests::seed_runtime_session(&first, channel).await;
        registry
            .register(provider.as_str().to_string(), first.clone())
            .await;
        registry
            .register(provider.as_str().to_string(), second.clone())
            .await;
        let mut first_rx =
            super::super::super::turn_completion_events::subscribe_turn_completion_events(&first);
        let mut second_rx =
            super::super::super::turn_completion_events::subscribe_turn_completion_events(&second);

        let result = super::finish_cancelled_provider_channel_mailbox(
            Some(&registry),
            Some(provider.as_str()),
            Some(channel.get()),
            "provider_known_cancelled_sibling_ownership_test",
            None,
        )
        .await;

        assert!(result.cleared_active_turn);
        assert!(result.global_active_decremented);
        assert!(result.has_pending_queue);
        assert_eq!(first.restart.global_active.load(Ordering::Relaxed), 1);
        assert_eq!(second.restart.global_active.load(Ordering::Relaxed), 0);
        assert!(
            first.mailbox_peek(channel).is_none(),
            "cancelled finish must not mint an empty mailbox on the first sibling"
        );
        let second_snapshot = second
            .mailbox_peek(channel)
            .expect("owning sibling mailbox should remain registered")
            .snapshot()
            .await;
        assert!(second_snapshot.cancel_token.is_none());
        assert_eq!(second_snapshot.intervention_queue.len(), 1);
        let global_snapshot =
            crate::services::turn_orchestrator::ChannelMailboxRegistry::global_handle(channel)
                .expect("global mirror should retain the owning sibling mailbox")
                .snapshot()
                .await;
        assert!(global_snapshot.cancel_token.is_none());
        assert_eq!(global_snapshot.intervention_queue.len(), 1);
        let event = tokio::time::timeout(Duration::from_secs(1), second_rx.recv())
            .await
            .expect("owning sibling completion event should not time out")
            .expect("owning sibling completion bus should remain open");
        assert_eq!(event.channel_id, channel);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), first_rx.recv())
                .await
                .is_err(),
            "non-owning sibling must not publish completion"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn providerless_stale_repair_uses_strict_per_runtime_mailbox_ownership() {
        let tempdir = tempfile::tempdir().expect("runtime root tempdir");
        let _env = TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", tempdir.path());
        let provider = ProviderKind::Claude;
        let registry = HealthRegistry::new();
        let first = super::super::super::make_shared_data_for_tests();
        let second = super::super::super::make_shared_data_for_tests();
        let channel = ChannelId::new(4_048_250);
        let token = Arc::new(CancelToken::new());

        assert!(
            first.mailbox_peek(channel).is_none(),
            "first registered runtime must not own the test channel"
        );
        second
            .mailbox(channel)
            .replace_queue(
                vec![intervention(4_048_251, "pending on owning runtime")],
                super::super::super::queue_persistence_context(&second, &provider, channel),
            )
            .await;
        assert!(
            super::super::super::mailbox_try_start_turn(
                &second,
                channel,
                token.clone(),
                UserId::new(4_048_252),
                MessageId::new(4_048_252),
            )
            .await
        );
        let global_before =
            crate::services::turn_orchestrator::ChannelMailboxRegistry::global_handle(channel)
                .expect("owning runtime should publish global handle");
        assert_eq!(
            global_before.snapshot().await.intervention_queue.len(),
            1,
            "test setup must leave a queued item on the owning runtime"
        );

        registry
            .register(provider.as_str().to_string(), first.clone())
            .await;
        registry
            .register(provider.as_str().to_string(), second.clone())
            .await;
        let mut first_rx =
            super::super::super::turn_completion_events::subscribe_turn_completion_events(&first);
        let mut second_rx =
            super::super::super::turn_completion_events::subscribe_turn_completion_events(&second);

        let result = super::stop_providerless_runtime_turn_preserving_watcher_strict_ownership(
            Some(&registry),
            channel.get(),
            "stale_mailbox_repair",
        )
        .await;

        assert!(result.had_active_turn);
        assert!(result.has_pending_queue);
        assert!(
            token.cancelled.load(Ordering::Relaxed),
            "owning runtime's active token should be cancelled by hard-stop cleanup"
        );
        let event = tokio::time::timeout(Duration::from_secs(1), second_rx.recv())
            .await
            .expect("completion event on owning runtime should not time out")
            .expect("owning runtime completion bus should remain open");
        assert_eq!(event.channel_id, channel);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), first_rx.recv())
                .await
                .is_err(),
            "non-owning first runtime must not publish a completion event"
        );
        assert!(
            first.mailbox_peek(channel).is_none(),
            "strict provider-less repair must not create a mailbox on the first runtime"
        );

        let second_snapshot = second
            .mailbox_peek(channel)
            .expect("owning runtime mailbox should remain registered")
            .snapshot()
            .await;
        assert!(second_snapshot.cancel_token.is_none());
        assert_eq!(second_snapshot.intervention_queue.len(), 1);
        let global_after =
            crate::services::turn_orchestrator::ChannelMailboxRegistry::global_handle(channel)
                .expect("global handle should still point at the owning mailbox");
        assert_eq!(
            global_after.snapshot().await.intervention_queue.len(),
            1,
            "global handle must not be overwritten by an empty first-runtime mailbox"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn unresolved_sibling_global_fallback_does_not_finish_mailbox() {
        let tempdir = tempfile::tempdir().expect("runtime root tempdir");
        let _env = TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", tempdir.path());
        let provider = ProviderKind::Claude;
        let registry = HealthRegistry::new();
        let non_owner = super::super::super::make_shared_data_for_tests();
        let owner = super::super::super::make_shared_data_for_tests();
        let channel = ChannelId::new(4_048_240);
        let token = Arc::new(CancelToken::new());
        owner
            .mailbox(channel)
            .replace_queue(
                vec![intervention(4_048_241, "pending without runtime")],
                super::super::super::queue_persistence_context(&owner, &provider, channel),
            )
            .await;
        assert!(
            super::super::super::mailbox_try_start_turn(
                &owner,
                channel,
                token.clone(),
                UserId::new(4_048_242),
                MessageId::new(4_048_242),
            )
            .await
        );
        registry
            .register(provider.as_str().to_string(), non_owner.clone())
            .await;

        let (result, logs) = capture_warns_async(|| async {
            super::stop_runtime_turn_preserving_watcher(
                Some(&registry),
                Some(provider.as_str()),
                Some(channel.get()),
                None,
                "hard_stop_unresolvable_test",
            )
            .await
        })
        .await;

        assert_eq!(result, HardStopRuntimeResult::default());
        assert!(!token.cancelled.load(Ordering::Relaxed));
        assert!(non_owner.mailbox_peek(channel).is_none());
        let owner_snapshot = owner
            .mailbox_peek(channel)
            .expect("owner mailbox must remain registered")
            .snapshot()
            .await;
        assert!(owner_snapshot.cancel_token.is_some());
        assert_eq!(owner_snapshot.intervention_queue.len(), 1);
        assert!(
            logs.contains("raw hard_stop fallback could not resolve the owning runtime"),
            "strand warning message missing from logs: {logs}"
        );
        assert!(
            logs.contains(&format!("channel_id={}", channel.get())),
            "strand warning must include channel_id: {logs}"
        );
        assert!(
            logs.contains("has_pending=true"),
            "strand warning must include has_pending=true: {logs}"
        );
    }
}

#[cfg(test)]
mod owning_runtime_http_tests {
    use super::super::HealthRegistry;
    use crate::services::provider::ProviderKind;
    use poise::serenity_prelude::ChannelId;

    #[tokio::test]
    async fn owning_runtime_http_uses_channel_matched_runtime() {
        let provider = ProviderKind::Claude;
        let registry = HealthRegistry::new();
        let first = super::super::super::make_shared_data_for_tests();
        let second = super::super::super::make_shared_data_for_tests();
        let first_channel = ChannelId::new(401_900_000_000_001);
        let second_channel = ChannelId::new(401_900_000_000_002);

        {
            let mut settings = first.settings.write().await;
            settings.allowed_channel_ids = vec![first_channel.get()];
        }
        {
            let mut settings = second.settings.write().await;
            settings.allowed_channel_ids = vec![second_channel.get()];
        }
        let _ = second
            .http
            .cached_bot_token
            .set("test-owning-runtime-token".to_string());

        registry
            .register(provider.as_str().to_string(), first.clone())
            .await;
        registry
            .register(provider.as_str().to_string(), second.clone())
            .await;

        assert!(
            super::owning_runtime_http_for_channel(&registry, &provider, second_channel)
                .await
                .is_some(),
            "channel-aware lookup must select the second same-provider runtime"
        );
        assert!(
            super::owning_runtime_http_for_channel(&registry, &provider, first_channel)
                .await
                .is_none(),
            "a first-runtime/name-only lookup would mask this missing owner HTTP"
        );
    }
}

#[cfg(test)]
mod post_cancel_drain_tests {
    use super::*;
    use crate::services::discord::health::test_support::isolated_runtime_root;
    use crate::services::discord::health::test_support::queued;
    use crate::services::turn_orchestrator::save_channel_queue;

    #[tokio::test]
    async fn queue_truth_drain_distinguishes_unreachable_from_empty() {
        let _root = isolated_runtime_root();
        let shared = discord::make_shared_data_for_tests();
        let registry = HealthRegistry::new();
        registry.register("claude".into(), shared.clone()).await;
        let channel = ChannelId::new(6038732);
        let empty =
            schedule_pending_queue_drain_after_cancel(&registry, "claude", channel, "test_empty")
                .await;
        assert_eq!(empty.queue_depth_after, Some(0));
        shared.mailboxes.insert_unreachable_for_test(channel);
        let lost =
            schedule_pending_queue_drain_after_cancel(&registry, "claude", channel, "test_lost")
                .await;
        shared.mailboxes.remove_fixture_for_test(channel);
        assert_eq!(lost.queue_depth_after, None);
        assert!(!lost.scheduled);
    }

    #[tokio::test]
    async fn drain_restores_disk_queue_and_role_override() {
        let _root = isolated_runtime_root();
        let shared = discord::make_shared_data_for_tests();
        let registry = HealthRegistry::new();
        let (channel, alternate) = (ChannelId::new(6_038_701), ChannelId::new(6_038_702));
        let provider = ProviderKind::Claude;
        registry
            .register(provider.as_str().to_string(), shared.clone())
            .await;
        assert!(
            shared
                .mailbox(channel)
                .snapshot()
                .await
                .intervention_queue
                .is_empty()
        );
        save_channel_queue(
            &provider,
            &shared.token_hash,
            channel,
            &[queued(6_038_703)],
            Some(alternate.get()),
        )
        .unwrap();
        let result = schedule_pending_queue_drain_after_cancel(
            &registry,
            provider.as_str(),
            channel,
            "test_drain",
        )
        .await;
        assert!(result.scheduled);
        assert_eq!(result.queue_depth_after, Some(1));
        assert_eq!(
            shared.dispatch.role_overrides.get(&channel).map(|v| *v),
            Some(alternate)
        );
    }
}

/// Stale-leak recovery of a typed TUI row: detection stays, nothing is resent.
#[cfg(test)]
mod o_stale_leak_cut_tests {
    use super::super::HealthRegistry;
    use super::leak_recovery_ledger::{
        LeakRecoveryLedgerIdentity, leak_recovery_record_confirmed_chunk,
        leak_recovery_unrelayed_range, render_leak_recovery_delivery,
    };
    use super::maybe_recover_completed_stale_leak;
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::discord::inflight::InflightTurnState;
    use crate::services::provider::ProviderKind;
    use crate::services::tui_o::channel_policy::{Adoption, BodyCheck};
    use crate::services::tui_o::cutover::test_override;
    use poise::serenity_prelude::ChannelId;

    const CASE: &str = "ADK_TEST_O_STALE_LEAK_CASE";
    const CHANNEL: u64 = 9_433_001;

    /// Runs `case` in a child whose HTTP goes through a local listener and counts the connections
    /// it opened: a Legacy resend must reach Discord's REST API first.
    fn discord_connections(case: &str) -> usize {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let root = tempfile::tempdir().unwrap();
        let stdout = root.path().join("stdout");
        let name = concat!(
            "services::discord::health::recovery::o_stale_leak_cut_tests::",
            "o_delegated_stale_leak_recovery_resends_nothing"
        );
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture", "--test-threads=1"])
            .env(CASE, case)
            .env("AGENTDESK_ROOT_DIR", root.path())
            .envs(
                [
                    "HTTPS_PROXY",
                    "HTTP_PROXY",
                    "ALL_PROXY",
                    "https_proxy",
                    "http_proxy",
                ]
                .map(|key| (key, &proxy)),
            )
            .env("NO_PROXY", "")
            .env("no_proxy", "")
            .stdout(std::fs::File::create(&stdout).unwrap())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut connections = 0;
        let status = loop {
            while listener.accept().is_ok() {
                connections += 1;
            }
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        while listener.accept().is_ok() {
            connections += 1;
        }
        let stdout = std::fs::read_to_string(stdout).unwrap();
        assert!(status.success(), "{case}: {stdout}");
        assert!(stdout.contains("1 passed; 0 failed; 0 ignored"), "{stdout}");
        connections
    }

    /// Records the first `confirmed` chunks of the turn's recovery as already delivered.
    fn seed_ledger(state: &InflightTurnState, confirmed: usize) -> usize {
        let (start, end) = leak_recovery_unrelayed_range(&state.full_response, 0).unwrap();
        let text =
            render_leak_recovery_delivery(&state.full_response, start, &ProviderKind::Claude);
        let chunks = crate::services::discord::formatting::split_message(&text.unwrap());
        let identity =
            LeakRecoveryLedgerIdentity::new(&ProviderKind::Claude, state, start, end, &chunks);
        for index in 0..confirmed.min(chunks.len()) {
            leak_recovery_record_confirmed_chunk(&identity, index, 9_433_100 + index as u64)
                .unwrap();
        }
        chunks.len()
    }

    /// A watcher-owned turn whose answer never reached its placeholder, as the leak detector sees it.
    async fn recover(case: &str) {
        let mut state: InflightTurnState = serde_json::from_value(serde_json::json!({
            "version": 9, "provider": "claude", "channel_id": CHANNEL, "channel_name": "adk-cc",
            "request_owner_user_id": 7, "user_msg_id": 9_433_010, "current_msg_id": 9_433_011,
            "current_msg_len": 0, "user_text": "prompt", "source": "text", "session_id": "session",
            "tmux_session_name": "AgentDesk-claude-adk-cc", "output_path": "/tmp/o-leak.jsonl",
            "input_fifo_path": null, "last_offset": 0, "full_response": "leaked answer body",
            "response_sent_offset": 0, "relay_owner_kind": "watcher", "runtime_kind": "claude_tui",
            "started_at": "2026-01-01 00:00:00", "updated_at": "2026-01-01 00:00:00"
        }))
        .unwrap();
        if case == "pending-resend" {
            state.full_response = "leaked answer line\n".repeat(200);
        }
        crate::services::discord::inflight::save_inflight_state(&state).unwrap();
        let shared = crate::services::discord::make_shared_data_for_tests();
        // A prior pass delivered every chunk (or only the first) but stopped before the offset.
        match case {
            "pending-confirmed" => assert_eq!(seed_ledger(&state, usize::MAX), 1),
            "pending-resend" => assert!(seed_ledger(&state, 1) > 1),
            _ => {}
        }
        shared
            .http
            .cached_bot_token
            .set("Bot o-leak".into())
            .unwrap();
        let registry = HealthRegistry::new();
        registry.register("claude".into(), shared.clone()).await;
        let owned = match case {
            "o" => vec![(CHANNEL, RuntimeHandoffKind::ClaudeTui)],
            _ => Vec::new(),
        };
        let pending = case.starts_with("pending");
        let _owned = if pending {
            test_override::force_candidates(&[(CHANNEL, RuntimeHandoffKind::ClaudeTui)])
        } else {
            test_override::force_channels(&owned)
        };
        let check = pending.then(|| BodyCheck::watch(CHANNEL, "leaked answer"));
        let channel = ChannelId::new(CHANNEL);
        let recovered =
            maybe_recover_completed_stale_leak(&registry, &ProviderKind::Claude, &shared, channel);
        // Only the confirm-only pass succeeds here: it sends nothing and persists the offset.
        assert_eq!(recovered.await, case == "pending-confirmed", "{case}");
        let Some(check) = check else {
            return;
        };
        check.assert_settled();
        assert_eq!(check.adoption(), Adoption::Pending, "{case}");
        // A confirm-only pass settles the turn as a delivery would; the others leave the row alone.
        let row =
            crate::services::discord::inflight::load_inflight_state(&ProviderKind::Claude, CHANNEL);
        let kept = (case != "pending-confirmed").then_some(0);
        assert_eq!(row.map(|row| row.response_sent_offset), kept, "{case}");
    }

    #[tokio::test]
    async fn o_delegated_stale_leak_recovery_resends_nothing() {
        if let Ok(case) = std::env::var(CASE) {
            return recover(&case).await;
        }
        // An unsent typed TUI row gets no EDIT or POST, selected, outside the selection or with
        // its adoption pending; only the confirm-only pass settles it, from the chunk ledger alone.
        for case in [
            "o",
            "legacy",
            "pending",
            "pending-resend",
            "pending-confirmed",
        ] {
            assert_eq!(discord_connections(case), 0, "{case}");
        }
    }
}

#[cfg(test)]
mod legacy_send_tests;

#[cfg(all(test, unix))]
pub(crate) use carried_turn_close::before_carried_archive_for_tests;
