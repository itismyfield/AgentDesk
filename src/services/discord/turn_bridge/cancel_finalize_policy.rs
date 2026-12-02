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

/// Returns true when any nested object inside `value` has `key` set to boolean `true`.
fn json_any_true_flag(value: &serde_json::Value, key: &str) -> bool {
    let mut stack = vec![value];
    while let Some(node) = stack.pop() {
        match node {
            serde_json::Value::Object(map) => {
                if map.get(key).and_then(serde_json::Value::as_bool) == Some(true) {
                    return true;
                }
                stack.extend(map.values());
            }
            serde_json::Value::Array(items) => stack.extend(items.iter()),
            _ => {}
        }
    }
    false
}

pub fn classify_turn_finished_dispatch_kind(
    dispatch_context: Option<&str>,
    dispatch_type: Option<&str>,
) -> Option<&'static str> {
    let parsed =
        dispatch_context.and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
    if parsed
        .as_ref()
        .is_some_and(|value| json_any_true_flag(value, "auto_queue"))
    {
        return Some("auto_queue");
    }
    match dispatch_type {
        Some("review-decision") => Some("review_decision"),
        _ => None,
    }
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

/// #3041 P1-2 (codex P1-a): resolve the AUTHORITATIVE owner channel a turn's
/// tmux session belongs to, so the bridge's availability check AND its delivery
/// lease acquire+advance key on the SAME channel the (possibly reused) watcher
/// leases+advances on.
///
/// A RECOVERED/restored bridge can reach delivery WITHOUT going through the
/// `TmuxReady`/`RuntimeReady` claim paths (which set `watcher_owner_channel_id =
/// claim.owner_channel_id()`). If it kept its dispatch `channel_id` (Y) while a
/// reused watcher leases on its owner channel (X), the two would hit DIFFERENT
/// `DeliveryLeaseCell`s and both could acquire+deliver = duplicate. Resolving
/// the session's owner channel from the registry here closes that gap in EVERY
/// path. When no reused watcher owns the session (`None`), the bridge owns its
/// own channel → fall back to `dispatch_channel_id`.
pub fn resolve_bridge_owner_channel(
    tmux_watchers: &TmuxWatcherRegistry,
    tmux_session_name: Option<&str>,
    dispatch_channel_id: ChannelId,
) -> ChannelId {
    tmux_session_name
        .and_then(|session| tmux_watchers.owner_channel_for_tmux_session(session))
        .unwrap_or(dispatch_channel_id)
}

#[cfg(test)]
mod dispatch_kind_tests {
    use super::classify_turn_finished_dispatch_kind;

    #[test]
    fn marks_nested_auto_queue_context_to_match_slo_sql_filter() {
        assert_eq!(
            classify_turn_finished_dispatch_kind(
                Some(r#"{"phase_gate":{"auto_queue":true}}"#),
                Some("implementation"),
            ),
            Some("auto_queue")
        );
    }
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

    /// Models exactly the receive loop's post-`try_recv` checkpoint:
    ///   1. pre-recv guard samples cancel — clear, proceed.
    ///   2. terminal frame (`Done`) lands in the channel.
    ///   3. user presses `/stop`; the token flips.
    ///   4. `try_recv` returns `Ok(Done)`.
    /// Without the fix, the bridge would handle `Done`, set `done = true`,
    /// and the next outer cancel arm (gated on `!done`) would suppress
    /// finalization — silently downgrading a user-stop to a recorded
    /// completion. With the fix, the post-recv re-sample drops the frame
    /// and routes to cancel finalization.
    #[test]
    fn cancel_flips_between_pre_guard_and_terminal_frame_drops_frame() {
        let (tx, rx) = mpsc::channel::<StreamMessage>();
        let token = CancelToken::new();

        // (1) pre-recv guard passes: cancel not yet set.
        let done = false;
        let pre_guard_cancel = cancel_requested(Some(&token));
        assert!(!pre_guard_cancel);
        assert!(!should_finalize_cancel_after_recv(done, pre_guard_cancel));

        // (2) terminal frame becomes available.
        tx.send(StreamMessage::Done {
            result: "completed".to_string(),
            session_id: None,
        })
        .expect("send Done");

        // (3) /stop fires — token flips AFTER pre-guard.
        token
            .cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);

        // (4) try_recv returns Ok(Done). The fix re-samples cancel here.
        let msg = rx.try_recv().expect("Done frame is available");
        assert!(matches!(msg, StreamMessage::Done { .. }));

        let post_recv_cancel = cancel_requested(Some(&token));
        assert!(post_recv_cancel, "token flipped before recv returned");

        let must_finalize = should_finalize_cancel_after_recv(done, post_recv_cancel);
        assert!(
            must_finalize,
            "#2289: post-recv re-sample MUST claim the outcome for cancel \
             when cancel raced ahead of a terminal frame"
        );

        // The fix's finalize_cancel_inner! macro would now run cancel
        // bookkeeping and `break 'outer`; we must NOT fall through to the
        // `Done` handler that would set `done = true`. Mimic the fixed
        // control flow: do not set `done`.
        // (Verifying the negative: had we processed the frame, `done`
        // would have flipped, suppressing the outer cancel arm.)
        assert!(!done, "Done frame must be dropped, not applied");
    }
}

#[cfg(test)]
mod bridge_owner_channel_resolution_tests {
    use super::*;

    fn live_watcher_handle(tmux_session_name: &str) -> TmuxWatcherHandle {
        TmuxWatcherHandle {
            tmux_session_name: tmux_session_name.to_string(),
            output_path: format!("/tmp/{tmux_session_name}.jsonl"),
            paused: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            resume_offset: Arc::new(std::sync::Mutex::new(None)),
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            pause_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            turn_delivered: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            last_heartbeat_ts_ms: Arc::new(std::sync::atomic::AtomicI64::new(0)),
        }
    }

    // #3041 P1-2 (codex P1-a): a RECOVERED/restored bridge whose dispatch channel
    // (Y) differs from a REUSED watcher's owner channel (X) for the SAME tmux
    // session must resolve the AUTHORITATIVE owner channel to X — so its
    // availability check and delivery-lease acquire+advance key on the SAME cell
    // the watcher leases+advances on (single-holder B2), not the dispatch
    // channel's separate cell (which would let both deliver = duplicate).
    #[test]
    fn recovered_bridge_resolves_reused_watcher_owner_channel_not_dispatch() {
        let registry =
            TmuxWatcherRegistry::new_with_coords(std::sync::Arc::new(dashmap::DashMap::new()));
        let tmux = "AgentDesk-claude-adk-cc-t1500000000000000001";
        let owner_channel_x = ChannelId::new(1_500_000_000_000_000_001);
        let dispatch_channel_y = ChannelId::new(2_600_000_000_000_000_002);
        assert_ne!(owner_channel_x, dispatch_channel_y);

        // A live (reused) watcher owns the session under channel X.
        registry.insert(owner_channel_x, live_watcher_handle(tmux));

        // The bridge dispatches on Y but the turn's session is owned by X →
        // resolve to X (the channel the watcher leases on), NOT Y.
        assert_eq!(
            resolve_bridge_owner_channel(&registry, Some(tmux), dispatch_channel_y),
            owner_channel_x,
            "a recovered bridge must lease on the reused watcher's owner channel, not its dispatch channel"
        );

        // The watcher's OWN lease channel is exactly its
        // `owner_channel_for_tmux_session` result — so the two truly match.
        assert_eq!(
            registry.owner_channel_for_tmux_session(tmux),
            Some(owner_channel_x),
            "the watcher's own lease channel must equal the resolved owner channel"
        );
    }
}
