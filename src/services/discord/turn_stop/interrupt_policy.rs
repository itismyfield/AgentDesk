use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ProviderTurnInterruptPlan {
    pub(super) keys: &'static [&'static str],
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderTurnInterruptOutcome {
    pub tmux_session: Option<String>,
    pub sent_keys: bool,
    pub fallback_sigint_pid: Option<u32>,
    pub missing_tmux_session: bool,
    pub sigint_target_missing: bool,
}

fn interrupt_is_sigint_only(provider: &ProviderKind, plan_keys_empty: bool) -> bool {
    plan_keys_empty && matches!(provider, ProviderKind::Claude)
}

pub(super) fn interrupt_sigint_target_missing(
    provider: &ProviderKind,
    plan_keys_empty: bool,
    ready_for_input: bool,
    resolved_sigint_pid: Option<u32>,
) -> bool {
    interrupt_is_sigint_only(provider, plan_keys_empty)
        && !ready_for_input
        && resolved_sigint_pid.is_none()
}

pub(super) fn provider_turn_interrupt_plan(
    provider: &ProviderKind,
) -> Option<ProviderTurnInterruptPlan> {
    match provider {
        ProviderKind::Claude => Some(ProviderTurnInterruptPlan { keys: &[] }),
        ProviderKind::Codex => Some(ProviderTurnInterruptPlan { keys: &["Escape"] }),
        ProviderKind::Antigravity | ProviderKind::Unsupported(_) => None,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ClaudeTurnInterruptDelivery {
    TuiEscape,
    StreamJsonControlRequest,
}

pub(crate) fn claude_turn_interrupt_delivery(
    pane_foreground_is_wrapper: bool,
) -> ClaudeTurnInterruptDelivery {
    if pane_foreground_is_wrapper {
        ClaudeTurnInterruptDelivery::StreamJsonControlRequest
    } else {
        ClaudeTurnInterruptDelivery::TuiEscape
    }
}

pub(crate) fn build_claude_interrupt_control_line(request_id: &str) -> String {
    serde_json::json!({
        "type": "control_request",
        "request_id": request_id,
        "request": { "subtype": "interrupt" }
    })
    .to_string()
}

pub(super) fn fallback_sigint_pid_for_provider(
    provider: &ProviderKind,
    ready_for_input: bool,
    provider_pid: Option<u32>,
) -> Option<u32> {
    match provider {
        ProviderKind::Claude => {
            if ready_for_input {
                None
            } else {
                provider_pid
            }
        }
        ProviderKind::Codex => provider_pid,
        ProviderKind::Antigravity | ProviderKind::Unsupported(_) => None,
    }
}

pub(in crate::services::discord) const ANONYMOUS_TURN_BRIDGE_TEARDOWN_REASON: &str =
    "turn_bridge_cancelled";

pub(super) fn claude_teardown_sigint_suppressed(provider: &ProviderKind, reason: &str) -> bool {
    matches!(provider, ProviderKind::Claude) && reason == ANONYMOUS_TURN_BRIDGE_TEARDOWN_REASON
}

#[cfg(test)]
mod sigint_target_missing_tests {
    use super::interrupt_sigint_target_missing;
    use crate::services::provider::ProviderKind;

    #[test]
    fn active_claude_without_pid_is_a_missed_interrupt() {
        assert!(
            interrupt_sigint_target_missing(&ProviderKind::Claude, true, false, None),
            "active claude with no resolvable PID must escalate (#3029 A), not silently succeed"
        );
    }

    #[test]
    fn active_claude_with_pid_is_not_missed() {
        assert!(
            !interrupt_sigint_target_missing(&ProviderKind::Claude, true, false, Some(42)),
            "a resolved PID means the SIGINT had a target — not a miss"
        );
    }

    #[test]
    fn idle_claude_without_pid_is_not_missed() {
        assert!(
            !interrupt_sigint_target_missing(&ProviderKind::Claude, true, true, None),
            "idle claude (ready_for_input=true) is intentionally skipped, not a miss (#3021)"
        );
    }

    #[test]
    fn wrapped_providers_are_not_sigint_only() {
        assert!(!interrupt_sigint_target_missing(
            &ProviderKind::Codex,
            false,
            false,
            None
        ));
    }
}

#[cfg(test)]
mod claude_session_preserving_interrupt_tests {
    use super::{
        ClaudeTurnInterruptDelivery, build_claude_interrupt_control_line,
        claude_turn_interrupt_delivery,
    };

    #[test]
    fn tui_pane_uses_escape_keystroke() {
        assert_eq!(
            claude_turn_interrupt_delivery(false),
            ClaudeTurnInterruptDelivery::TuiEscape
        );
    }

    #[test]
    fn wrapper_pane_uses_stream_json_control_request() {
        assert_eq!(
            claude_turn_interrupt_delivery(true),
            ClaudeTurnInterruptDelivery::StreamJsonControlRequest
        );
    }

    #[test]
    fn control_request_envelope_matches_agent_sdk_interrupt_shape() {
        let line = build_claude_interrupt_control_line("req-123");
        let parsed: serde_json::Value = serde_json::from_str(&line).expect("valid json line");
        assert_eq!(parsed["type"], "control_request");
        assert_eq!(parsed["request_id"], "req-123");
        assert_eq!(parsed["request"]["subtype"], "interrupt");
        assert!(!line.contains('\n'), "envelope is a single line");
    }
}

#[cfg(test)]
mod claude_teardown_sigint_tests {
    use super::{ANONYMOUS_TURN_BRIDGE_TEARDOWN_REASON, claude_teardown_sigint_suppressed};
    use crate::services::provider::ProviderKind;

    #[test]
    fn claude_anonymous_teardown_suppresses_sigint() {
        assert!(
            claude_teardown_sigint_suppressed(
                &ProviderKind::Claude,
                ANONYMOUS_TURN_BRIDGE_TEARDOWN_REASON
            ),
            "claude on an anonymous turn_bridge teardown must NOT receive the session-killing SIGINT"
        );
    }

    #[test]
    fn claude_user_explicit_stop_keeps_sigint() {
        for reason in [
            "/stop",
            "!stop",
            "reaction remove ⏳",
            "!skill stop",
            "!cc stop",
            "mailbox_cancel_active_turn",
            "watchdog timeout",
        ] {
            assert!(
                !claude_teardown_sigint_suppressed(&ProviderKind::Claude, reason),
                "user-explicit / watchdog stop ({reason}) must still SIGINT claude (stop preserved)"
            );
        }
    }

    #[test]
    fn non_claude_providers_are_unaffected() {
        for provider in [ProviderKind::Codex] {
            assert!(
                !claude_teardown_sigint_suppressed(
                    &provider,
                    ANONYMOUS_TURN_BRIDGE_TEARDOWN_REASON
                ),
                "non-claude provider must keep its existing teardown SIGINT behaviour"
            );
        }
    }
}
