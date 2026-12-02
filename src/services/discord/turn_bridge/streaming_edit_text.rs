//! Pure streaming-edit text + pre-submission TUI prompt-error classifiers for
//! the turn bridge.
//!
//! #3479 Phase-1 rank-4 extraction: byte-identical value-in/value-out helpers
//! the relay streaming path and quiescence-gate consult — the status-panel
//! streaming-edit body composer, and the pre-submission / transport
//! TUI prompt-error predicates that decide whether to re-queue a follow-up or
//! skip the quiescence gate. None touch `shared`/`http`/async IO; each is
//! unit-tested. Moved verbatim from `turn_bridge/mod.rs` and re-exported there
//! so call sites stay identical.

use super::*;

pub(in crate::services::discord) fn build_turn_bridge_streaming_edit_text(
    current_portion: &str,
    status_block: &str,
    provider: &ProviderKind,
) -> String {
    super::formatting::build_status_panel_streaming_edit_text(
        current_portion,
        status_block,
        provider,
    )
}

pub(in crate::services::discord) fn bridge_streaming_rollover_should_skip(
    current_portion: &str,
) -> bool {
    super::response_sanitizer::subagent_notification_card::streaming_rollover_should_skip(
        current_portion,
    )
}

/// #3813 Phase 1b: should the streaming status-edit gate open on this loop pass?
///
/// The default gate opens only once every `status_interval` (default 5s), which
/// forces the very first assistant answer to wait up to that interval before it
/// reaches Discord. This predicate adds a single-shot fast lane: when the FIRST
/// non-empty assistant text portion is observed (`!first_answer_relayed &&
/// !current_portion_empty`), the gate opens immediately regardless of the
/// interval, so the opening answer is relayed without the 5s delay.
///
/// After that first non-empty edit the caller flips `first_answer_relayed`, so
/// every subsequent pass falls back to the pure `elapsed_ge_interval` throttle —
/// the fast lane never fires twice and status/tool-only passes (empty portion)
/// never consume it.
pub(in crate::services::discord) fn bridge_streaming_edit_gate_open(
    elapsed_ge_interval: bool,
    first_answer_relayed: bool,
    current_portion_empty: bool,
) -> bool {
    elapsed_ge_interval || (!first_answer_relayed && !current_portion_empty)
}

/// Presentation-independent classification captured from a raw provider error.
///
/// Provider errors are rendered as folded, actionable guidance before terminal
/// finalization. Keep the lifecycle decisions alongside that presentation so
/// requeue and quiescence behavior do not depend on the rendered text shape.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::services::discord) struct TuiErrorClassification {
    input_not_submitted: bool,
    pre_submission_prompt_error: bool,
    claude_followup_requeue_prompt_error: bool,
    claude_followup_busy_readiness_timeout: bool,
    transport_error_should_skip_quiescence: bool,
}

impl TuiErrorClassification {
    pub(in crate::services::discord) fn not_submitted() -> Self {
        Self {
            input_not_submitted: true,
            transport_error_should_skip_quiescence: true,
            ..Self::default()
        }
    }

    pub(in crate::services::discord) fn input_not_submitted(self) -> bool {
        self.input_not_submitted
    }
}

pub(in crate::services::discord) fn classify_raw_tui_error(
    provider: &ProviderKind,
    error_text: &str,
) -> TuiErrorClassification {
    let pre_submission_prompt_error = match provider {
        ProviderKind::Claude => {
            crate::services::claude_tui::input::is_prompt_ready_timeout_error(error_text)
        }
        ProviderKind::Codex => {
            crate::services::codex_tui::input::is_prompt_ready_timeout_error(error_text)
        }
        _ => false,
    };
    let claude_followup_requeue_prompt_error = matches!(provider, ProviderKind::Claude)
        && pre_submission_prompt_error
        && error_text.contains("follow-up prompt input readiness");
    // A follow-up readiness timeout only reaches this classifier when the tmux
    // pane is still alive (the capture that produced the timeout proves the pane
    // exists). The producer derives its two witnesses from that same pane
    // snapshot:
    //   previous_tui_turn_still_running = tmux_pane_alive && !prompt_marker_detected
    //   prompt_marker_detected          = tmux_pane_alive && REPL idle at a prompt
    // They are mutually exclusive and each implies tmux_pane_alive, so their
    // union is exactly "pane-alive readiness timeout". A live pane means the
    // resumed provider session is intact — the follow-up input simply failed to
    // confirm in time — so the empty-response no-handshake fallback must NOT kill
    // it for a fresh retry (that would drop the resumed session and start over,
    // violating the restart live-turn-preservation contract). #4605 covered only
    // the first witness (pane busy, no marker); the second (pane idle at a ready
    // prompt — a *more* certain "session alive" signal, and the exact restart
    // follow-up case) leaked through to fresh-session (#4640). A genuinely failed
    // resume surfaces a stale session_id error in the output file, which
    // output_file_has_stale_resume_error_after_offset detects and retries ahead
    // of this preserve path, so widening here cannot mask a real resume failure.
    let claude_followup_busy_readiness_timeout = claude_followup_requeue_prompt_error
        && (error_text.contains("previous_tui_turn_still_running=true")
            || error_text.contains("prompt_marker_detected=true"));
    let transport_error_should_skip_quiescence = match provider {
        ProviderKind::Claude => {
            pre_submission_prompt_error
                || error_text == "Timeout waiting for output file"
                || error_text.starts_with("timeout waiting for claude tui transcript file")
                || error_text.contains("claude tui session died")
        }
        ProviderKind::Codex => {
            pre_submission_prompt_error
                || error_text == "Timeout waiting for output file"
                || error_text.contains("codex tui session died")
        }
        _ => false,
    };

    TuiErrorClassification {
        input_not_submitted: false,
        pre_submission_prompt_error,
        claude_followup_requeue_prompt_error,
        claude_followup_busy_readiness_timeout,
        transport_error_should_skip_quiescence,
    }
}

pub(in crate::services::discord) fn bridge_pre_submission_tui_prompt_error(
    provider: &ProviderKind,
    full_response: &str,
    classification: TuiErrorClassification,
) -> bool {
    if classification.pre_submission_prompt_error {
        return true;
    }
    let Some(error_text) = full_response
        .trim_start()
        .strip_prefix("Error:")
        .map(str::trim_start)
    else {
        return false;
    };
    match provider {
        ProviderKind::Claude => {
            crate::services::claude_tui::input::is_prompt_ready_timeout_error(error_text)
        }
        ProviderKind::Codex => {
            crate::services::codex_tui::input::is_prompt_ready_timeout_error(error_text)
        }
        _ => false,
    }
}

pub(in crate::services::discord) const CLAUDE_TUI_FOLLOWUP_REQUEUE_DELIVERY_NOTICE: &str = "";

pub(in crate::services::discord) fn bridge_claude_tui_followup_busy_readiness_timeout(
    provider: &ProviderKind,
    runtime_kind: Option<crate::services::agent_protocol::RuntimeHandoffKind>,
    classification: TuiErrorClassification,
) -> bool {
    matches!(provider, ProviderKind::Claude)
        && matches!(
            runtime_kind,
            Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui)
        )
        && classification.claude_followup_busy_readiness_timeout
}

pub(in crate::services::discord) fn bridge_claude_tui_followup_requeue_prompt_error(
    provider: &ProviderKind,
    runtime_kind: Option<crate::services::agent_protocol::RuntimeHandoffKind>,
    full_response: &str,
    classification: TuiErrorClassification,
) -> bool {
    if !matches!(provider, ProviderKind::Claude)
        || !matches!(
            runtime_kind,
            Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui)
        )
    {
        return false;
    }
    if classification.claude_followup_requeue_prompt_error {
        return true;
    }
    let Some(error_text) = full_response
        .trim_start()
        .strip_prefix("Error:")
        .map(str::trim_start)
    else {
        return false;
    };
    crate::services::claude_tui::input::is_prompt_ready_timeout_error(error_text)
        && error_text.contains("follow-up prompt input readiness")
}

/// #3885 (reworked): same-input-aware gate for the claude_tui follow-up
/// pre-submit requeue.
///
/// A follow-up pre-submit readiness timeout normally requeues the inflight
/// message — the pre-submit assumption is "the prompt never reached the pane, so
/// re-injecting is safe". The risk is a DUPLICATE: when the SAME input already
/// landed on the pane (it is still streaming, or it just completed), the turn it
/// drives already delivers the response, so a requeue re-injects a second copy →
/// duplicate prose relay.
///
/// The first cut of #3885 gated this on a CHANNEL-SCOPED busy probe: suppress
/// whenever the pane was busy. That probe has ZERO correlation to *which* turn
/// is streaming, so it conflated two cases:
///   - (A) the SAME input is the streaming/just-completed turn → requeue dups
///     (must suppress), and
///   - (B) a DIFFERENT prior turn occupies the pane while a genuinely-unsubmitted
///     follow-up waits behind it → suppressing DROPS the follow-up (it is
///     finalized as a transport-error failure and never retried).
/// It also missed the already-COMPLETED same-input case (idle pane → probe reads
/// not-busy → requeue → dup).
///
/// This gate instead keys on INPUT CORRELATION. `same_input_occupies_pane` is
/// true only when the recorded prompt anchor for this pane resolves to THIS
/// inflight's user message id (see
/// [`claude_tui_followup_same_input_occupies_pane`]): the same input already
/// landed (streaming or just-completed) so the response is covered. A
/// different/absent anchor means the follow-up is genuinely unsubmitted, so it
/// STILL requeues and stays preserved in the mailbox. Dispatch remains blocked
/// by the active-turn snapshot guard until finalization publishes the completion
/// event that kicks the drain. This preserves the original dup-prevention for
/// case (A) without the case-(B) drop or the already-completed dup.
///
/// `requeue_candidate` is the base decision (feature enabled + readiness-timeout
/// error).
pub(in crate::services::discord) fn claude_tui_followup_requeue_streaming_aware(
    requeue_candidate: bool,
    same_input_occupies_pane: bool,
) -> bool {
    requeue_candidate && !same_input_occupies_pane
}

/// #3885 (reworked): does the input that occupies the pane match THIS follow-up?
///
/// `anchor_message_id` is the message id of the prompt anchor recorded for this
/// pane (`tui_prompt_dedupe::prompt_anchor_for_response`, a non-consuming peek);
/// it is the user-message id of the prompt the relay last submitted to the pane,
/// which equals the synthetic inflight's `user_msg_id`. When it matches this
/// inflight's `inflight_user_msg_id`, the same input already landed (it is the
/// streaming or just-completed turn) and a requeue would duplicate its prose.
///
/// A `None` anchor (none recorded / TTL-expired / channel mismatch) or a
/// mismatched id means a DIFFERENT input — or none — holds the pane, so the
/// follow-up is genuinely unsubmitted and must be preserved (requeued/deferred),
/// not suppressed. `inflight_user_msg_id == 0` (id-0 synthetic turns) never
/// matches: `record_prompt_anchor` rejects a zero message id, so a recorded
/// anchor is always nonzero and the zero guard avoids a false suppression.
pub(in crate::services::discord) fn claude_tui_followup_same_input_occupies_pane(
    anchor_message_id: Option<u64>,
    inflight_user_msg_id: u64,
) -> bool {
    inflight_user_msg_id != 0 && anchor_message_id == Some(inflight_user_msg_id)
}

pub(in crate::services::discord) fn bridge_tui_transport_error_should_skip_quiescence(
    provider: &ProviderKind,
    runtime_kind: Option<crate::services::agent_protocol::RuntimeHandoffKind>,
    full_response: &str,
    classification: TuiErrorClassification,
) -> bool {
    let legacy_error_text = full_response
        .trim_start()
        .strip_prefix("Error:")
        .map(str::trim_start);

    match (provider, runtime_kind) {
        (
            ProviderKind::Claude,
            Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui),
        ) => {
            bridge_pre_submission_tui_prompt_error(provider, full_response, classification)
                || classification.transport_error_should_skip_quiescence
                || legacy_error_text.is_some_and(|error_text| {
                    error_text == "Timeout waiting for output file"
                        || error_text.starts_with("timeout waiting for claude tui transcript file")
                        || error_text.contains("claude tui session died")
                })
        }
        (
            ProviderKind::Codex,
            Some(crate::services::agent_protocol::RuntimeHandoffKind::CodexTui),
        ) => {
            bridge_pre_submission_tui_prompt_error(provider, full_response, classification)
                || classification.transport_error_should_skip_quiescence
                || legacy_error_text.is_some_and(|error_text| {
                    error_text == "Timeout waiting for output file"
                        || error_text.contains("codex tui session died")
                })
        }
        _ => false,
    }
}

#[cfg(test)]
mod streaming_edit_text_tests {
    use super::*;

    #[test]
    fn legacy_streaming_edit_sanitizes_subagent_notification_3777() {
        let current_portion = r#"<subagent_notification>
{"agent_path":"/tmp/agent","status":{"completed":"Read-only review complete.\n\nVERDICT: CLEAN"}}
</subagent_notification>"#;
        let rendered = build_turn_bridge_streaming_edit_text(
            current_portion,
            "⠙ 계속 처리 중",
            &ProviderKind::Codex,
        );

        assert!(rendered.contains("Subagent completed"));
        assert!(rendered.contains("Read-only review complete."));
        assert!(rendered.contains("VERDICT: CLEAN"));
        assert!(!rendered.contains("계속 처리 중"));
        assert!(!rendered.contains("<subagent_notification>"));
        assert!(!rendered.contains("agent_path"));
        assert!(!rendered.contains("/tmp/agent"));
    }
}

#[cfg(test)]
mod pre_submission_tui_prompt_error_tests {
    use super::*;
    use crate::services::agent_protocol::RuntimeHandoffKind;

    #[test]
    fn classifier_matches_wrapped_readiness_errors() {
        assert!(bridge_pre_submission_tui_prompt_error(
            &ProviderKind::Claude,
            "Error: timeout waiting for claude tui follow-up prompt input readiness after 45s; reason=prompt_marker_not_detected; previous_tui_turn_still_running=true; capture_available=true",
            TuiErrorClassification::default(),
        ));
        assert!(bridge_pre_submission_tui_prompt_error(
            &ProviderKind::Codex,
            "Error: timeout waiting for codex tui follow-up prompt input readiness after 45s; reason=composer_not_detected; previous_tui_turn_still_running=true; capture_available=true",
            TuiErrorClassification::default(),
        ));
        assert!(!bridge_pre_submission_tui_prompt_error(
            &ProviderKind::Claude,
            "Error: claude tui session died during follow-up output reading",
            TuiErrorClassification::default(),
        ));
        assert!(!bridge_pre_submission_tui_prompt_error(
            &ProviderKind::Claude,
            "timeout waiting for claude tui follow-up prompt input readiness after 45s",
            TuiErrorClassification::default(),
        ));
    }

    #[test]
    fn classifier_rejects_post_submit_and_ambiguous_tui_errors() {
        for response in [
            "Error: claude tui session died after prompt submit",
            "Error: claude tui prompt submit confirmation unavailable after 3 retries; capture_available=false",
            "Error: claude tui prompt submit left draft after 3 enter retries; prompt_marker_detected=true; prompt_draft_detected=true; capture_available=true",
            "Error: Timeout waiting for output file",
        ] {
            assert!(
                !bridge_pre_submission_tui_prompt_error(
                    &ProviderKind::Claude,
                    response,
                    TuiErrorClassification::default(),
                ),
                "{response} must not be retried as a fresh prompt"
            );
        }
    }

    // ---- #3885 (reworked): same-input-aware follow-up requeue gate ----
    //
    // The base requeue decision (`requeue_candidate`) is UNCHANGED; the gate is
    // now keyed on INPUT CORRELATION (`same_input_occupies_pane`) instead of a
    // channel-scoped busy probe. These pin that:
    //   - the SAME input already on the pane (streaming OR just-completed) does
    //     NOT requeue → the covering turn delivers, no duplicate prose relay
    //     (original dup-prevention + the already-completed dup, both closed);
    //   - a genuinely-unsubmitted follow-up (different/absent anchor) STILL
    //     requeues → the deferred idle-queue kickoff defers it behind any
    //     occupying turn instead of DROPPING it as a transport-error failure.

    #[test]
    fn same_input_on_pane_suppresses_followup_requeue_no_dup_relay() {
        // (1b) + (2): the same input already landed on the pane and is either
        // still streaming or just completed (anchor still resolves to this
        // inflight). Requeuing would re-inject a duplicate, so the candidate must
        // be suppressed — the streaming/completed turn already delivers the prose.
        assert!(!claude_tui_followup_requeue_streaming_aware(true, true));
    }

    #[test]
    fn different_or_absent_pane_input_still_requeues_so_followup_is_deferred_not_dropped() {
        // (1a): a DIFFERENT prior turn occupies the pane (or it is quiescent) and
        // this follow-up's prompt never reached the TUI. The candidate must stay
        // true so the follow-up is requeued, preserved behind the live turn, and
        // kicked by the completion event instead of letting the suppressed path
        // finalize it as a transport-error drop.
        assert!(claude_tui_followup_requeue_streaming_aware(true, false));
    }
}
