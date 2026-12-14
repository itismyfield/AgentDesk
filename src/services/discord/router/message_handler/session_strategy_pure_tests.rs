use adk_discord::services::discord::placeholder_live_events::PlaceholderLiveEvents;
use adk_discord::services::discord::turn_bridge::process_resumed_event;
use adk_runtime::services::observability::turn_lifecycle::TurnEvent;
use adk_runtime::services::provider::ProviderKind;
#[cfg(unix)]
use adk_runtime::services::tui_turn_state::TuiTurnState;
use agentdesk::router_test_support::planned_session_strategy_event;
#[cfg(unix)]
use agentdesk::router_test_support::{
    HostedTuiPromptReadinessSnapshot, classify_claude_tui_followup_submission,
};
use poise::serenity_prelude as serenity;

#[test]
fn herdr_restart_classifies_reconnect_without_restore_banner() {
    let selected = "provider-session-123";
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        for activity in ["idle", "busy"] {
            let events = PlaceholderLiveEvents::default();
            let channel = serenity::ChannelId::new(3_654);
            let render = |event: Option<&TurnEvent>| {
                if let Some(event) = event {
                    events.set_session_panel_lifecycle_event(
                        channel,
                        None,
                        event.meta().kind,
                        &event.details_json_for_test(),
                    );
                }
                events.claim_session_banner_line(channel, &provider)
            };
            let selected_event =
                planned_session_strategy_event(true, Some(selected), "selector_loaded", None);
            assert!(
                render(selected_event.as_ref()).is_none(),
                "{provider:?} {activity}: selector on the reconnected execution must not produce a banner"
            );
            assert!(selected_event.is_none());
            let banner = render(Some(&process_resumed_event(selected)))
                .expect("confirmed successor resume produces the existing banner");
            assert!(banner.contains("기존 세션 복원"));
            assert!(
                events
                    .claim_session_banner_line(channel, &provider)
                    .is_none()
            );
        }
    }
}

// #3208 (A): when the prior turn is genuinely in-flight (authoritative JSONL
// Streaming/UserSubmitted), the follow-up classifier flags a busy diagnostic
// with `previous_tui_turn_still_running=true`. The intake layer routes this to
// the queue-defer path WITHOUT entering the 45s readiness poll (gated on
// `transcript_turn_state.is_busy()`), so no readiness-timeout error surfaces.
#[cfg(unix)]
#[test]
fn claude_busy_followup_defers_to_queue_without_readiness_poll() {
    for busy in [TuiTurnState::Streaming, TuiTurnState::UserSubmitted] {
        assert!(
            busy.is_busy(),
            "{busy:?} must be the gate that skips the 45s readiness poll"
        );
        let snapshot = HostedTuiPromptReadinessSnapshot::jsonl_authoritative(true);
        let diagnostic = classify_claude_tui_followup_submission(
            &snapshot,
            "attached",
            None,
            "missing",
            busy,
            "AgentDesk-claude-adk-cc",
        )
        .expect("busy turn must yield a defer diagnostic");
        assert!(
            diagnostic.previous_tui_turn_still_running,
            "genuine busy turn must mark previous_tui_turn_still_running"
        );
        assert_eq!(diagnostic.transcript_turn_state, busy);
    }
}
