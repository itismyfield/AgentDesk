//! Pure cancel/finalize-policy decision helpers for the turn bridge.
//!
//! #3479 Phase-1 rank-3 extraction: these are the byte-identical
//! value-in/value-out predicates the relay receive loop and finalization
//! path consult — cancel-vs-terminal-frame priority, headless-delivery
//! cancel suppression, final-transcript eligibility, owner-channel
//! resolution, and the turn-finished dispatch-kind classifier. None touch
//! `shared`/`http`/async IO; each is unit-tested. Moved verbatim from
//! `turn_bridge/mod.rs` and re-exported there so call sites stay identical.

use super::*;

pub(in crate::services::discord) fn sync_inflight_restart_mode_from_cancel(
    cancel_token: &crate::services::provider::CancelToken,
    inflight_state: &mut InflightTurnState,
) -> bool {
    let new_mode = cancel_token.restart_mode();
    if inflight_state.restart_mode == new_mode {
        return false;
    }
    match new_mode {
        Some(mode) => inflight_state.set_restart_mode(mode),
        None => inflight_state.clear_restart_mode(),
    }
    true
}

/// #2289: classifies a stream frame as one that — if processed — would set
/// `done = true` and so could suppress the outer cancel arm (which is
/// gated on `!done`).
///
/// Currently `Done` and `Error` are the only `Ok(msg)` arms that flip
/// `done = true` in the receive-loop body. `Disconnected` is handled
/// separately via the `TryRecvError::Disconnected` branch and has its own
/// re-sample.
///
/// IMPORTANT: when adding a new variant that sets `done = true` in the
/// receive loop, add it here too so the post-`try_recv` cancel re-sample
/// keeps closing the full TOCTOU window. The compiler cannot catch the
/// miss because the loop body uses field destructuring rather than a
/// shared classifier.
#[inline]
pub fn is_done_setting_terminal_frame(
    msg: &crate::services::agent_protocol::StreamMessage,
) -> bool {
    use crate::services::agent_protocol::StreamMessage::*;
    matches!(
        msg,
        Done { .. } | CodexTuiTerminalDone { .. } | ClaudeTuiTerminalDone { .. } | Error { .. }
    )
}

/// #2289 cancel-vs-terminal-frame priority decision.
///
/// Models the post-`try_recv` re-sample in the relay receive loop. When a
/// terminal frame (`Done`) or `Disconnected` is returned, we re-read the
/// cancel flag because `/stop` may have flipped between the pre-`try_recv`
/// guard and the receive call. If the cancel raced ahead, the cancel
/// finalization path must claim the outcome instead of letting `done = true`
/// be set from the frame (which would silently downgrade a user-stop into a
/// recorded completion / empty turn).
///
/// Returns `true` iff the caller must drop the just-received frame and run
/// cancel finalization.
#[inline]
pub fn should_finalize_cancel_after_recv(done: bool, cancel_requested: bool) -> bool {
    // `!done` enforces the documented "whichever observed terminal state
    // first wins" rule: if a previous iteration already set `done = true`
    // (e.g. a `Done` arrived during the drain window before the user's
    // cancel), keep that completion classification.
    !done && cancel_requested
}

pub fn should_suppress_headless_delivery_for_cancel(cancel_token: Option<&CancelToken>) -> bool {
    cancel_requested(cancel_token)
        && !cancel_token.is_some_and(crate::services::provider::CancelToken::is_completion_cleanup)
}

#[allow(clippy::too_many_arguments)]
pub fn should_record_final_turn_transcript(
    is_prompt_too_long: bool,
    resume_failure_detected: bool,
    recovery_retry: bool,
    rx_disconnected: bool,
    tmux_handed_off: bool,
    bridge_output_delegated: bool,
    terminal_delivery_committed: bool,
    preserve_inflight_for_cleanup_retry: bool,
    full_response: &str,
) -> bool {
    !(is_prompt_too_long
        || resume_failure_detected
        || recovery_retry
        || (rx_disconnected && tmux_handed_off && full_response.is_empty())
        || bridge_output_delegated
        || !terminal_delivery_committed
        || preserve_inflight_for_cleanup_retry)
        && !full_response.trim().is_empty()
}

#[cfg(test)]
mod transcript_delivery_gate_tests {
    use super::should_record_final_turn_transcript;

    #[test]
    fn generated_but_undelivered_dm_response_is_not_transcript_completion_evidence() {
        assert!(
            !should_record_final_turn_transcript(
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                true,
                "오늘 윤호 수면 루틴에서 바뀐 점이 있을까요?",
            ),
            "a generated response with failed outbound delivery must stay retryable"
        );
    }

    #[test]
    fn delivered_dm_response_can_be_transcript_completion_evidence() {
        assert!(should_record_final_turn_transcript(
            false,
            false,
            false,
            false,
            false,
            false,
            true,
            false,
            "오늘 윤호 수면 루틴에서 바뀐 점이 있을까요?",
        ));
    }
}

#[cfg(test)]
mod cancel_recv_toctou_tests {
    //! #2289: post-`try_recv` cancel re-sample. The relay receive loop must
    //! drop a terminal frame and run cancel finalization when `/stop` flips
    //! the cancel token AFTER the pre-recv guard passed but BEFORE the
    //! receive call returned the frame.

    use super::{should_finalize_cancel_after_recv, should_suppress_headless_delivery_for_cancel};
    use crate::services::agent_protocol::StreamMessage;
    use crate::services::provider::{CancelToken, cancel_requested};
    use std::sync::mpsc;

    #[test]
    fn priority_helper_matches_documented_truth_table() {
        // The documented rule:
        //   - cancel wins iff the loop has not yet observed a terminal
        //     completion (`done == false`)
        //   - once `done == true` (a prior iteration set it from a `Done`
        //     observed before cancel), the completion classification
        //     sticks and a later cancel becomes a no-op (UX: "stop after
        //     completion is a no-op").
        assert!(should_finalize_cancel_after_recv(false, true));
        assert!(!should_finalize_cancel_after_recv(false, false));
        assert!(!should_finalize_cancel_after_recv(true, true));
        assert!(!should_finalize_cancel_after_recv(true, false));
    }

    #[test]
    fn headless_delivery_cancel_gate_allows_normal_completion_cleanup() {
        let completed = CancelToken::new();
        completed.mark_completion_cleanup();
        completed
            .cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);

        assert!(cancel_requested(Some(&completed)));
        assert!(
            !should_suppress_headless_delivery_for_cancel(Some(&completed)),
            "normal completion cleanup must not drop the terminal headless response"
        );

        let stopped = CancelToken::new();
        stopped
            .cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(
            should_suppress_headless_delivery_for_cancel(Some(&stopped)),
            "real user/watchdog cancellation must still suppress terminal delivery"
        );
    }

    #[test]
    fn cancel_flips_between_pre_guard_and_terminal_frame_drops_frame() {
        use super::is_done_setting_terminal_frame;
        let cases = [
            (
                "done",
                Some(StreamMessage::Done {
                    result: "completed".to_string(),
                    session_id: None,
                }),
            ),
            (
                "error",
                Some(StreamMessage::Error {
                    message: "provider rpc failed".to_string(),
                    stdout: String::new(),
                    stderr: String::new(),
                    exit_code: None,
                }),
            ),
            ("disconnect", None),
        ];
        for (case, frame) in cases {
            let (tx, rx) = mpsc::channel();
            let token = CancelToken::new();
            let pre_guard_cancel = cancel_requested(Some(&token));
            assert!(!pre_guard_cancel, "{case}");
            assert!(
                !should_finalize_cancel_after_recv(false, pre_guard_cancel),
                "{case}"
            );

            let sender = if let Some(frame) = frame {
                tx.send(frame).expect("terminal frame available");
                Some(tx)
            } else {
                drop(tx);
                None
            };
            token
                .cancelled
                .store(true, std::sync::atomic::Ordering::Relaxed);

            match rx.try_recv() {
                Ok(frame) => {
                    assert!(is_done_setting_terminal_frame(&frame), "{case}");
                    assert!(
                        matches!(
                            (case, frame),
                            ("done", StreamMessage::Done { .. })
                                | ("error", StreamMessage::Error { .. })
                        ),
                        "{case}"
                    );
                }
                Err(error) => {
                    assert_eq!(case, "disconnect");
                    assert_eq!(error, mpsc::TryRecvError::Disconnected);
                }
            }
            let post_recv_cancel = cancel_requested(Some(&token));
            assert!(post_recv_cancel, "{case}");
            assert!(
                should_finalize_cancel_after_recv(false, post_recv_cancel),
                "#2289 {case}"
            );
            assert!(
                !should_finalize_cancel_after_recv(true, post_recv_cancel),
                "#2289 {case}: prior completion wins"
            );
            drop(sender);
        }
    }

    /// The classifier must list every Ok variant that flips `done = true`.
    #[test]
    fn terminal_frame_classifier_matches_loop_done_assignments() {
        use super::is_done_setting_terminal_frame;
        // These two are the Ok arms that set done = true today.
        assert!(is_done_setting_terminal_frame(&StreamMessage::Done {
            result: String::new(),
            session_id: None,
        }));
        assert!(is_done_setting_terminal_frame(&StreamMessage::Error {
            message: String::new(),
            stdout: String::new(),
            stderr: String::new(),
            exit_code: None,
        }));
        // Sample of non-terminal variants that must NOT trip the gate.
        assert!(!is_done_setting_terminal_frame(&StreamMessage::Text {
            content: "hi".to_string(),
        }));
        assert!(!is_done_setting_terminal_frame(
            &StreamMessage::OutputOffset { offset: 42 }
        ));
    }

    #[test]
    fn cancel_after_non_terminal_ok_does_not_drop_frame_directly() {
        let token = CancelToken::new();
        token
            .cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);

        // Production sites gate the post-recv re-sample on
        // `matches!(msg, StreamMessage::Done { .. })` BEFORE calling the
        // helper. Model that here: only `Done` proceeds to the priority
        // check; everything else short-circuits and is processed.
        let non_terminal = StreamMessage::Text {
            content: "partial output".to_string(),
        };
        let must_finalize_now = matches!(non_terminal, StreamMessage::Done { .. })
            && should_finalize_cancel_after_recv(false, cancel_requested(Some(&token)));
        assert!(
            !must_finalize_now,
            "non-terminal Ok variants must NOT be dropped by the post-recv \
             re-sample; their payload (handoff/offset/watcher debt) must be \
             applied before cancel finalizes on the next iteration"
        );

        // For comparison, the same scenario with a Done frame DOES finalize.
        let terminal = StreamMessage::Done {
            result: "completed".to_string(),
            session_id: None,
        };
        let must_finalize_terminal = matches!(terminal, StreamMessage::Done { .. })
            && should_finalize_cancel_after_recv(false, cancel_requested(Some(&token)));
        assert!(
            must_finalize_terminal,
            "Done MUST finalize: it would otherwise set done = true and \
             suppress the outer cancel arm"
        );
    }
}
