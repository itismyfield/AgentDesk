use super::footer_view_reconciler;
use super::gateway::DiscordGateway;
use super::inflight::optional_message_id;
use super::recovery_paths::restart::dispose_recovery_relay_outcome;
use super::recovery_paths::shared::RecoveryRelayOutcome;
use super::settings::{
    load_last_session_path, resolve_role_binding,
    validate_bot_channel_routing_with_provider_channel,
};
use super::turn_stop::stale_inflight_message;
use super::turn_view_reconciler::note_intake_turn_completed as tv_done;
use super::*;
use crate::db::turns::TurnTokenUsage;
use crate::services::agent_protocol::{RuntimeHandoff, RuntimeHandoffKind, StreamMessage};
use crate::services::git::GitCommand;
#[cfg(unix)]
use crate::services::tmux_diagnostics::build_tmux_death_diagnostic;
use crate::utils::format::tail_with_ellipsis;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(unix)]
use std::path::Path;

// Settlement is shared with restart recovery on every platform; only the
// pane/source capture entry points inside this module require Unix.
#[path = "recovery_engine/idle_captured_response.rs"]
mod idle_captured_response;
#[cfg(unix)]
pub use idle_captured_response::recover_idle_partial_response;
#[cfg(all(unix, any(test, feature = "test-support")))]
pub use idle_captured_response::recover_idle_partial_response_from_ready_source;

#[path = "recovery_engine/status_panel.rs"]
mod recovery_status_panel;
#[path = "recovery_engine/status_panel_completion_producer.rs"]
mod status_panel_completion_producer;
use self::status_panel_completion_producer::*;

#[cfg(all(test, unix))]
#[path = "recovery_engine/legacy_restart_replay_tests.rs"]
mod legacy_restart_replay_tests;

// #3479 r8: behavior-preserving extraction of pure clusters into leaf modules.
#[path = "recovery_engine/jsonl_extract.rs"]
mod jsonl_extract;
#[path = "recovery_engine/phase_policy.rs"]
mod phase_policy;
// #3479 item-2: behavior-preserving extraction of the terminal-success watcher /
// recovery start-offset helper cluster into a leaf module.
#[path = "recovery_engine/terminal_watcher.rs"]
mod terminal_watcher;
// #3479 item-2: behavior-preserving extraction of the inflight-state derivation
// helper cluster (handoff message, ready-for-input probes, worktree info /
// spawn-cwd derivation) into a leaf module.
#[path = "recovery_engine/analytics_transcript.rs"]
pub(in crate::services::discord) mod analytics_transcript;
#[cfg(unix)]
#[path = "recovery_engine/producer_resume.rs"]
pub mod producer_resume;
#[path = "recovery_engine/rebind_runtime.rs"]
mod rebind_runtime;
#[path = "recovery_engine/relay_output_replacements.rs"]
pub mod relay_output_replacements;
#[path = "recovery_engine/state_extractors.rs"]
mod state_extractors;
// #3834: behavior-preserving extraction of the manual-rebind recovery path
// (`rebind_inflight_for_channel` + its private `codex_tui_*` / `Pending*` support
// cluster and unit tests) into a leaf module. `RebindOutcome` / `RebindError` stay
// in this root module (shared with `rebind_runtime` + external callers); the entry
// point is re-exported below so external call sites stay byte-identical.
#[path = "recovery_engine/manual_rebind/mod.rs"]
pub mod manual_rebind;
#[path = "recovery_engine/manual_rebind_output_path.rs"]
mod manual_rebind_output_path;
#[path = "recovery_engine/manual_rebind_override.rs"]
mod manual_rebind_override;
#[path = "recovery_engine/routing_orphan.rs"] // #3869 routing-orphan finalize
pub mod routing_orphan;
#[path = "recovery_engine/terminal_text_idempotency.rs"]
mod terminal_text_idempotency;
// #3834: behavior-preserving extraction of the runtime-rediscovery recovery path
// (`reregister_active_turn_from_inflight` + its private
// `reseed_watcher_owned_finalizer_ledger` helper and unit tests) into a leaf
// module. The entry point is re-exported below so external call sites
// (`watchers::lifecycle`, `manual_rebind`, the restart-path reattach calls) stay
// byte-identical.
#[path = "recovery_engine/runtime.rs"]
pub mod runtime;
// #3834 r2: behavior-preserving extraction of the terminal recovery delivery /
// visible completion helpers and their tests into a leaf module. Entry points
// are re-imported below so sibling modules and restart recovery call sites keep
// their existing names.
#[path = "recovery_engine/completion_delivery.rs"]
pub mod completion_delivery;
#[path = "recovery_engine/restart_notice.rs"]
mod restart_notice;
#[path = "recovery_engine/unadopted_answer.rs"]
mod unadopted_answer;
// #3834 r2: behavior-preserving extraction of the restart-path inflight recovery
// scan (`restore_inflight_turns`) plus its tmux retry/output-path helpers into a
// leaf module. Entry points are re-exported below so external paths stay stable.
#[cfg(any(test, feature = "test-support"))]
#[path = "recovery_engine/o_cut_recorder.rs"]
pub mod o_cut_recorder;
#[cfg(test)]
#[path = "recovery_engine/o_recovery_cut_tests.rs"]
mod o_recovery_cut_tests;
#[path = "recovery_engine/restore_inflight.rs"]
pub mod restore_inflight;
pub use completion_delivery::CapturedReadyDeliveryCommit;
#[cfg(unix)]
#[path = "recovery_engine/consent_endpoint.rs"]
pub mod consent_endpoint;
#[cfg(unix)]
#[path = "recovery_engine/herdr_admitted_restart.rs"]
pub mod herdr_admitted_restart;
#[cfg(unix)]
#[path = "recovery_engine/herdr_before_start_restart.rs"]
pub mod herdr_before_start_restart;
#[cfg(unix)]
#[path = "recovery_engine/herdr_row_end.rs"]
pub mod herdr_row_end;
#[cfg(unix)]
#[path = "recovery_engine/herdr_stale_turn.rs"]
pub mod herdr_stale_turn;
#[path = "recovery_engine/o_delivery_progress.rs"]
pub mod o_delivery_progress;
#[cfg(all(test, unix))]
#[path = "recovery_engine/turn_mode_restart_tests.rs"]
mod turn_mode_restart_tests;
// Unix only, like the `execution_identity` comparison it calls.
#[cfg(unix)]
#[path = "recovery_engine/herdr_attach.rs"]
pub mod herdr_attach;
#[cfg(unix)]
#[path = "recovery_engine/herdr_reader.rs"]
pub mod herdr_reader;
#[cfg(unix)]
#[path = "recovery_engine/herdr_server_replaced.rs"]
pub mod herdr_server_replaced;
#[cfg(unix)]
#[path = "recovery_engine/host_reconcile.rs"]
pub mod host_reconcile;
// #4111: behavior-preserving extraction of guarded Codex rollout persist-outcome
// handling before restart-path watcher spawn into a leaf module.
#[path = "recovery_engine/restore_persist_outcome.rs"]
mod restore_persist_outcome;
// #4380: crash-restart relay-resume guard (yield-gate escape-hatch predicate +
// black-hole DLQ backstop). Lives here (a non-giant) so declaring it never
// re-inflates the discord/mod.rs giant; unix-gated to match its callers (the
// `tmux` watcher yield gate and the recovery watcher spawn path). The predicate +
// backstop are re-exported at `pub(in crate::services::discord)` so the yield gate
// in `tmux.rs` and the recovery re-adopt path can reach them.
#[cfg(unix)]
#[path = "recovery_engine/crash_resume_guard.rs"]
mod crash_resume_guard;
#[cfg(unix)]
pub(in crate::services::discord) use self::crash_resume_guard::{
    crash_readopt_live_relay_resume_required, guard_readopt_relay_resume_or_dead_letter,
};

// Re-import moved items so existing call sites stay byte-identical.
use self::jsonl_extract::extract_response_from_output;
use self::phase_policy::{
    can_fast_path_captured_full_response, recovery_has_post_work_ready_evidence,
    recovery_phase_for_existing_inflight_rebind, recovery_ready_without_output_already_delivered,
    recovery_ready_without_output_has_captured_response,
    recovery_terminal_delivery_already_committed,
};
// `extract_response_from_output_pub` is re-exported (not just re-imported) so the
// `recovery_engine::extract_response_from_output_pub` path stays valid for the
// turn_bridge / tmux_restart_handoff external callers.
pub use self::jsonl_extract::{
    extract_response_from_output_pub, extract_response_from_output_range,
    success_result_end_offset_after_offset,
};
// #3479 item-2: re-import the externally-called terminal-watcher helpers so the
// existing call sites stay byte-identical. The remaining cluster members
// (`terminal_success_watcher_stop_allowed`, `jsonl_tail_contains_terminal_end_sentinel`,
// `TERMINAL_SUCCESS_DRAIN_QUIET_PERIOD`) are only used inside the submodule and
// stay private to it.
use self::terminal_watcher::{
    output_has_bytes_after_offset, recovery_watcher_start_offset_for_state,
    terminal_success_output_drained_for_recovery,
};
// #3479 item-2: re-import the inflight-state derivation helpers used by the root
// module so the existing call sites stay byte-identical. The cluster-internal
// members (the worktree path/branch/info/git helpers, `recovery_dispatch_id`,
// `recovery_requires_worktree_context` and `inflight_ready_for_input_without_tui_pane`)
// stay private to the submodule.
use self::rebind_runtime::{resolve_rebind_runtime_state, spawn_codex_tui_rebind_relay_output};
use self::state_extractors::{
    inflight_or_legacy_tmux_ready_for_input, interrupted_recovery_message, recovery_spawn_adk_cwd,
    recovery_tmux_session_name, restore_recovered_session_worktree,
};
// `save_missing_session_handoff` is re-exported (not just re-imported) so the
// `recovery_engine::save_missing_session_handoff` path stays valid for the
// `recovery_paths::restart` external caller.
pub(super) use self::state_extractors::save_missing_session_handoff;
// #3834: `rebind_inflight_for_channel` is re-exported (not just re-imported) so the
// `recovery_engine::rebind_inflight_for_channel` path stays valid for its `health`
// caller. Its private cluster (`codex_tui_*`, `Pending*`) is not re-exported.
#[cfg(any(test, feature = "test-support"))]
pub use self::manual_rebind::rebind_inflight_for_channel_with_liveness;
pub use self::manual_rebind::{
    rebind_inflight_for_channel, rebind_inflight_for_channel_with_minimum_start_offset,
};
pub use self::manual_rebind_override::ManualRebindOverrides;
pub(in crate::services::discord) use self::runtime::reregister_active_turn_from_inflight_under_episode_guard;
// #3834: `reregister_active_turn_from_inflight` is re-exported (not just
// re-imported) so the `recovery_engine::reregister_active_turn_from_inflight`
// path stays valid for its `watchers::lifecycle` caller (via the `recovery`
// alias) and so the root's `restore_inflight_turns` reattach call sites stay
// byte-identical. Its private `reseed_watcher_owned_finalizer_ledger` helper is
// not re-exported.
use self::completion_delivery::{
    CapturedRecoveryDelivery, RECOVERED_WITHOUT_TEXT, RecoveryCompletionOutcome,
    complete_recovery_visible_turn, relay_captured_recovery_terminal_notice,
    relay_captured_recovery_terminal_notice_with_gateway, relay_recovery_body_notice,
    relay_recovery_body_to_placeholder, relay_recovery_terminal_notice,
    should_advance_recovery_dispatch_after_relay,
};
pub(in crate::services::discord) use self::completion_delivery::{
    carries_body, relay_recovered_body_to_placeholder, relay_recovered_terminal_text_to_placeholder,
};
pub use self::restore_inflight::{finish_recovered_turn_mailbox, restore_inflight_turns};
use self::restore_persist_outcome::{RestorePersistOutcome, restore_codex_rollout_output_path};
pub use self::runtime::reregister_active_turn_from_inflight;
pub use self::terminal_text_idempotency::RecoveryDeliveryContext;
// #3479: re-import the analytics + transcript helpers so root call sites stay
// byte-identical. `recovered_transcript_turn_id` is gated on test builds — the root
// reaches it only from its unit test (prod calls it inside analytics_transcript).
#[cfg(any(test, feature = "test-support"))]
pub use self::analytics_transcript::recovered_transcript_turn_id;
use self::analytics_transcript::{
    extract_turn_analytics_from_output, lookup_turn_finished_dispatch_kind,
    persist_recovered_transcript, recovered_turn_duration_ms,
};

/// #2428 H5: exponential backoff (+ jitter) for the 3-attempt recovery retry
/// loops in this module. Budget contract (Codex pass-1 review): the old fixed
/// schedule waited 1000+1000 = 2000ms total; the new gap schedule
/// `[700, 1300, 2000]`ms + 0..=100ms jitter preserves that wall-clock budget
/// (callers sleep on attempts 1 and 2: 700+1300 = 2000ms, jitter only adds)
/// while waking ~300ms earlier on average for sub-second transients. The
/// third slot is reachable only if a future change adds attempts; it caps the
/// per-gap wait. `attempt` is 1-indexed = the attempt that *just failed*;
/// call only when another attempt will actually run (`if attempt < 3`).
pub(super) fn recovery_retry_backoff(attempt: u32) -> std::time::Duration {
    // Gap schedule between attempts 1→2, 2→3, 3→4, …: 700ms, 1300ms, 2000ms.
    // The 700 + 1300 = 2000ms sum is what makes the 3-attempt total grace
    // window equal to the old fixed-1s × 3 budget. Do not adjust either of
    // the first two values without also reviewing every caller and updating
    // the budget contract above.
    const SCHEDULE_MS: [u64; 3] = [700, 1300, 2000];
    const MAX_BASE_MS: u64 = 2000;
    let idx = attempt.saturating_sub(1) as usize;
    let base_ms = SCHEDULE_MS
        .get(idx)
        .copied()
        .unwrap_or(MAX_BASE_MS)
        .min(MAX_BASE_MS);
    // Add 0..=100ms uniform jitter so simultaneous retries (e.g. two
    // channels recovering at once) do not lock-step into the same wakeup.
    use rand::Rng;
    let jitter_ms = rand::thread_rng().gen_range(0..=100);
    std::time::Duration::from_millis(base_ms + jitter_ms)
}

#[cfg(test)]
mod recovery_retry_backoff_tests {
    use super::recovery_retry_backoff;
    use std::time::Duration;

    #[test]
    fn backoff_preserves_3_attempt_total_budget() {
        // Budget contract: 3-attempt loop with sleeps on attempts 1 and 2
        // must equal the old fixed-1s × 3 budget (= 2000ms wait time)
        // within the jitter envelope. This is the regression the Codex
        // pass-1 review flagged.
        let total = recovery_retry_backoff(1) + recovery_retry_backoff(2);
        // Lower bound: 700 + 1300 = 2000ms with zero jitter on both calls.
        assert!(total >= Duration::from_millis(2000), "got {total:?}");
        // Upper bound: 800 + 1400 = 2200ms with max jitter on both calls.
        assert!(total <= Duration::from_millis(2200), "got {total:?}");
    }
}

enum_labels!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum RecoveryPhase {
        Pending => "pending",
        WatcherReattach => "watcher_reattach",
        InflightRestore => "inflight_restore",
        Done => "done",
    }
    pub fn as_str(&self) -> &'static str
);

impl RecoveryPhase {
    pub(crate) fn from_str(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "watcher_reattach" => Some(Self::WatcherReattach),
            "inflight_restore" => Some(Self::InflightRestore),
            "done" => Some(Self::Done),
            _ => None,
        }
    }

    pub fn from_optional_str(value: Option<&str>) -> Option<Self> {
        value.and_then(Self::from_str)
    }
}

use crate::services::discord::host_liveness;
use crate::services::{provider::session_probe::SessionLiveness, session_host::HostPresence};

/// Restart decisions with side effects use the shared execution guard. An unclear
/// observation on a host-aware turn leaves its row and restart report in place.
async fn restart_execution_alive(
    shared: &SharedData,
    provider: &ProviderKind,
    row: &inflight::InflightTurnState,
    name: Option<&str>,
    require_live_pane: bool,
) -> Option<bool> {
    let Some(name) = name else {
        return Some(false);
    };
    let typed = host_aware_restart(provider, name);
    let owned_name = name.to_owned();
    let owned_row = row.clone();
    let observed = tokio::task::spawn_blocking(move || {
        let row = typed.then_some(&owned_row);
        if require_live_pane {
            match retry_liveness(|| host_liveness::observe_liveness(&owned_name, row)) {
                SessionLiveness::Alive => Some(true),
                SessionLiveness::Missing => Some(false),
                _ => None,
            }
        } else {
            let presence = retry_host_observation(
                || host_liveness::observe_presence(&owned_name, row),
                |presence| {
                    matches!(
                        presence,
                        Some(HostPresence::Missing | HostPresence::ProbeFailed)
                    )
                },
            );
            match presence {
                Some(HostPresence::Present) => Some(true),
                Some(HostPresence::Missing) => Some(false),
                _ => None,
            }
        }
    })
    .await
    .ok()
    .flatten();
    if !typed {
        return Some(observed.unwrap_or(true));
    }
    if observed == Some(false)
        && matches!(
            host_liveness::tmux_verdict_gate(
                shared,
                provider,
                row.channel_id,
                name,
                SessionLiveness::Missing,
                if require_live_pane {
                    "restore_inflight_pane"
                } else {
                    "restore_inflight_session"
                },
            )
            .await,
            inflight::KeyedTeardown::Kept,
        )
    {
        return None;
    }
    observed
}

fn host_aware_restart(provider: &ProviderKind, name: &str) -> bool {
    match provider {
        ProviderKind::Claude => true,
        ProviderKind::Codex => {
            crate::services::turn_host::herdr_turn_switched_on_for(provider)
                && !host_liveness::local_tmux(name, None)
        }
        _ => false,
    }
}

fn retry_host_observation<T>(mut observe: impl FnMut() -> T, retry: impl Fn(&T) -> bool) -> T {
    let mut observed = observe();
    for attempt in 1..=2 {
        if !retry(&observed) {
            break;
        }
        std::thread::sleep(recovery_retry_backoff(attempt));
        observed = observe();
    }
    observed
}

fn retry_liveness(observe: impl FnMut() -> SessionLiveness) -> SessionLiveness {
    retry_host_observation(observe, |liveness| {
        matches!(
            liveness,
            SessionLiveness::Missing | SessionLiveness::ProbeFailed
        )
    })
}

// Explicit rebind still requires positive liveness before it can claim a watcher.
fn observe_liveness_with_retry(name: &str) -> SessionLiveness {
    retry_liveness(|| host_liveness::observe_liveness(name, None))
}

async fn settle_retired_runtime<F, Fut>(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
    channel_id: ChannelId,
    relay: F,
) where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = CapturedRecoveryDelivery>,
{
    if state.runtime_kind != Some(RuntimeHandoffKind::LegacyTmuxWrapper)
        || inflight::row_is_current_generation(state, shared.restart.current_generation)
    {
        return;
    }
    let actor = super::mailbox_snapshot(shared, channel_id).await;
    let pin = inflight::InflightEpisodePin::from_state(state);
    if actor.cancel_token.as_ref().is_some_and(|token| {
        actor.active_user_message_id.map(|id| id.get()) != Some(state.effective_finalizer_turn_id())
            || token.turn_nonce() != state.turn_nonce.as_deref()
            || crate::services::provider::cancel_requested(Some(token))
    }) || inflight::load_inflight_state(provider, state.channel_id).is_none_or(|current| {
        !pin.matches_state(&current) || current.save_generation != state.save_generation
    }) {
        return;
    }
    let committed = if state.terminal_delivery_completed() || state.terminal_receipt.is_some() {
        state.clone()
    } else {
        let mut delivery = relay(interrupted_recovery_message(state, "")).await;
        if !matches!(
            delivery.outcome,
            RecoveryRelayOutcome::Delivered | RecoveryRelayOutcome::NoticeOnly
        ) {
            return;
        }
        delivery.body_withheld = true;
        let Some(committed) = completion_delivery::commit_captured_ready_delivery(
            &shared.mailbox(channel_id),
            completion_delivery::CapturedReadyDeliveryCommit {
                shared: shared.clone(),
                state: state.clone(),
                actor: actor.cancel_token.clone(),
                quiet_restart_generation: None,
                delivery,
            },
        )
        .await
        else {
            return;
        };
        committed.state
    };
    let mut claim = super::turn_finalizer::SyntheticClaimSnapshot::from_row(&committed);
    claim.recovery_actor = actor.cancel_token.as_ref().map(Arc::downgrade);
    idle_captured_response::retire_captured_ready_response(
        shared,
        provider,
        &committed,
        claim,
        |snapshot| {
            idle_captured_response::finish_recovered_turn_mailbox_for_captured_state(
                shared, provider, &committed, snapshot,
            )
        },
    )
    .await;
}

fn runtime_kind_for_restore(
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
) -> Option<RuntimeHandoffKind> {
    match state.runtime_kind {
        Some(RuntimeHandoffKind::LegacyTmuxWrapper) => return None,
        Some(RuntimeHandoffKind::ClaudeTui) if *provider != ProviderKind::Claude => return None,
        Some(RuntimeHandoffKind::CodexTui) if *provider != ProviderKind::Codex => return None,
        Some(kind) => return Some(kind),
        None => {}
    }
    if !provider.uses_managed_tmux_backend() {
        return Some(RuntimeHandoffKind::ProcessBackend);
    }
    let session = state.tmux_session_name.as_deref()?;
    let path = state.output_path.as_deref()?;
    let kind = match provider {
        ProviderKind::Claude => RuntimeHandoffKind::ClaudeTui,
        ProviderKind::Codex => RuntimeHandoffKind::CodexTui,
        _ => return None,
    };
    let runtime_marker = crate::services::tmux_common::resolve_tmux_runtime_kind_marker(session);
    let binding = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(session);
    if runtime_marker.is_some_and(|observed| observed != kind)
        || binding
            .as_ref()
            .is_some_and(|binding| binding.runtime_kind != kind)
    {
        return None;
    }
    let matching_binding = binding.is_some_and(|binding| {
        binding.output_path == path
            && state
                .session_id
                .as_deref()
                .is_none_or(|id| binding.session_id.as_deref() == Some(id))
    });
    let matching_marker = runtime_marker == Some(kind)
        && match provider {
            ProviderKind::Claude => {
                rebind_runtime::claude_rebind_transcript_path(path).is_some()
                    && state.session_id.as_deref().is_none_or(|id| {
                        std::path::Path::new(path)
                            .file_stem()
                            .and_then(|name| name.to_str())
                            == Some(id)
                    })
            }
            ProviderKind::Codex => {
                crate::services::codex_tui::session::read_codex_tui_rollout_marker(session)
                    .is_some_and(|rollout| {
                        crate::services::codex_tui::session::codex_tui_rollout_paths_same(
                            &rollout.rollout_path,
                            std::path::Path::new(path),
                        ) && state
                            .session_id
                            .as_deref()
                            .is_none_or(|id| rollout.session_id.as_deref() == Some(id))
                    })
            }
            _ => false,
        };
    ((matching_binding || matching_marker) && std::path::Path::new(path).is_file()).then_some(kind)
}

fn runtime_handoff_for_recovery(
    runtime_kind: RuntimeHandoffKind,
    output_path: String,
    tmux_session_name: String,
    session_id: Option<String>,
    last_offset: u64,
) -> Option<RuntimeHandoff> {
    Some(match runtime_kind {
        RuntimeHandoffKind::LegacyTmuxWrapper => return None,
        RuntimeHandoffKind::ClaudeTui => RuntimeHandoff::ClaudeTui {
            transcript_path: output_path,
            tmux_session_name,
            last_offset,
            turn_read: None,
        },
        RuntimeHandoffKind::CodexTui => RuntimeHandoff::CodexTui {
            rollout_path: output_path,
            thread_id: session_id,
            tmux_session_name,
            last_offset,
        },
        RuntimeHandoffKind::ProcessBackend => RuntimeHandoff::ProcessBackend {
            output_path,
            session_name: tmux_session_name,
            last_offset,
        },
    })
}

fn emit_recovery_quality_event(
    provider: &ProviderKind,
    channel_id: u64,
    dispatch_id: Option<&str>,
    session_key: Option<&str>,
    turn_id: Option<&str>,
    agent_id: Option<&str>,
    reason: &str,
) {
    crate::services::observability::emit_agent_quality_event(
        crate::services::observability::AgentQualityEvent {
            // #3562: prefer the turn_id as the source_event_id so this quality
            // row joins back to turn_started/turn_finished on the same standard
            // key (turn_analytics keys source_event_id = turn_id). Fall back to
            // the legacy session_key → dispatch_id chain when no turn_id exists.
            source_event_id: turn_id
                .map(str::to_string)
                .or_else(|| session_key.map(str::to_string))
                .or_else(|| dispatch_id.map(str::to_string)),
            correlation_id: dispatch_id
                .map(str::to_string)
                .or_else(|| session_key.map(str::to_string)),
            agent_id: agent_id.map(str::to_string),
            provider: Some(provider.as_str().to_string()),
            channel_id: Some(channel_id.to_string()),
            card_id: None,
            dispatch_id: dispatch_id.map(str::to_string),
            event_type: "recovery_fired".to_string(),
            payload: serde_json::json!({
                "reason": reason,
                "session_key": session_key,
                "turn_id": turn_id,
            }),
        },
    );
}

/// #896: Outcome of a successful [`rebind_inflight_for_channel`] call.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RebindOutcome {
    pub tmux_session: String,
    pub channel_id: u64,
    pub initial_offset: u64,
    /// `true` when a tmux watcher was spawned by this call. On unix this is
    /// always true on success. On non-unix builds watcher spawning is a
    /// no-op, so this reads `false` even though the inflight file was
    /// written.
    pub watcher_spawned: bool,
    /// #897 P2 #2 — `true` when a pre-existing watcher handle was present
    /// for this channel and has been cancelled + replaced by the freshly
    /// spawned one. Operators use this to distinguish a clean vacant claim
    /// from a zombie-slot recovery, which is the common case where an old
    /// watcher kept its DashMap entry after its tmux exited.
    pub watcher_replaced: bool,
}

/// #896: Errors from [`rebind_inflight_for_channel`]. Map 1:1 to HTTP status
/// codes in the `/api/inflight/rebind` handler.
#[derive(Debug)]
pub enum RebindError {
    /// Target tmux session is not alive — nothing to rebind to. 404.
    TmuxNotAlive { tmux_session: String },
    /// A persisted or supplied Discord channel id was zero. 400.
    ChannelIdZero,
    /// An inflight state already exists for this channel. Caller must clear
    /// it (force-kill or natural completion) before rebinding. 409.
    InflightAlreadyExists,
    /// The exact inflight episode reserved by automatic recovery was replaced
    /// before the lock-held rebind mutation. The replacement is untouched.
    InflightEpisodeChanged,
    /// The tmux pane is still writing to a deleted or replaced output fd, so
    /// rebinding the pathname would silently follow the wrong file. 409.
    StaleOutputPath {
        tmux_session: String,
        output_path: String,
        live_fd: String,
        live_inode: Option<u64>,
        live_path: String,
    },
    /// Channel is not bound to the requested provider in the role-map. 400.
    ChannelNotBound,
    /// A direct TUI tmux session was detected, but `/api/inflight/rebind` can
    /// only respawn wrapper-output watchers. Direct TUI recovery must go
    /// through the runtime-specific rehydrate/idle relay path instead.
    RuntimeBindingUnavailable {
        tmux_session: String,
        runtime_kind: RuntimeHandoffKind,
    },
    /// The pane is a Herdr execution no reconcile admitted: refused before any write, or, when
    /// the admission is withdrawn mid-rebind, with the row written; no watcher is claimed. 409.
    WatcherWithheld { tmux_session: String },
    /// `tmux_session` not provided and no in-memory session supplies a
    /// channel_name — cannot derive the canonical tmux session name. 400.
    ChannelNameMissing,
    /// Unrecoverable internal error (inflight write, lock poisoning, etc.). 500.
    Internal(String),
}

impl std::fmt::Display for RebindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TmuxNotAlive { tmux_session } => {
                write!(f, "tmux session not alive: {tmux_session}")
            }
            Self::ChannelIdZero => write!(f, "channel id must be non-zero"),
            Self::InflightAlreadyExists => {
                write!(f, "inflight state already exists for this channel")
            }
            Self::InflightEpisodeChanged => {
                write!(f, "reserved inflight episode changed before rebind")
            }
            Self::StaleOutputPath {
                tmux_session,
                output_path,
                live_fd,
                live_inode,
                live_path,
            } => {
                write!(
                    f,
                    "StaleOutputPath: tmux session {tmux_session} still writes to fd {live_fd}"
                )?;
                if let Some(inode) = live_inode {
                    write!(f, " (inode {inode})")?;
                }
                write!(
                    f,
                    " via {live_path}; refusing to rebind pathname {output_path}"
                )
            }
            Self::ChannelNotBound => write!(f, "channel is not bound for this provider"),
            Self::RuntimeBindingUnavailable {
                tmux_session,
                runtime_kind,
            } => write!(
                f,
                "watcher rebind unavailable for {} tmux session {tmux_session}",
                runtime_kind.as_str()
            ),
            Self::WatcherWithheld { tmux_session } => write!(
                f,
                "host not admitted: Herdr execution {tmux_session} has no reconcile admission; no watcher was claimed"
            ),
            Self::ChannelNameMissing => write!(
                f,
                "channel name missing — pass tmux_session or pre-register the channel"
            ),
            Self::Internal(msg) => write!(f, "internal: {msg}"),
        }
    }
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub use rebind_runtime::codex_rebind_complete_for_tests;
#[cfg(any(test, feature = "test-support"))]
pub use rebind_runtime::codex_rebind_spawn_for_tests;
#[cfg(any(test, feature = "test-support"))]
pub use restore_persist_outcome::codex_restart_output_for_tests;

#[cfg(all(test, unix))]
#[path = "recovery_engine/o_settlement_tests.rs"]
pub(in crate::services::discord) mod o_settlement_tests;

#[cfg(all(unix, any(test, feature = "test-support")))]
pub fn interrupted_recovery_message_for_test(
    row: &inflight::InflightTurnState,
    text: &str,
) -> String {
    interrupted_recovery_message(row, text)
}
