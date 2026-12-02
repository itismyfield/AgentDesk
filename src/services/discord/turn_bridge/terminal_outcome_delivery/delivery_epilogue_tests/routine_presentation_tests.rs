use super::*;
use serde_json::json;

fn pin(row: &mut InflightTurnState, terminal: &str) {
    let mut encoded = serde_json::to_value(&*row).unwrap();
    encoded["routine_presentation"] = json!({"policy":"claude_process_c1", "terminal":terminal});
    *row = serde_json::from_value(encoded).unwrap();
    row.tmux_session_name = None;
    row.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::ProcessBackend);
    crate::services::discord::inflight::save_inflight_state(row).unwrap();
}

#[tokio::test]
async fn i8117_no_reply_settles_without_body_banner_or_retry() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let body = "진행1\n진행2\n진행3\n진행4\nNO_REPLY";
    let mut driver =
        TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 0).with_body(body.into());
    pin(&mut driver.inflight, "no_reply");
    let (ctx, state) = driver.parts();
    let output = adk_test_support::test_support::wait::await_within(
        run_terminal_outcome_delivery(ctx, state),
        adk_test_support::test_support::wait::WAIT_CAP,
    )
    .await;
    assert!(output.terminal_delivery_committed);
    assert!(
        output.status_panel_terminal_committed,
        "a quiet success can settle the session status"
    );
    assert!(
        !output.bridge_should_emit_completion,
        "quiet success needs no footer POST"
    );
    assert!(
        driver.published_bodies.lock().unwrap().is_empty(),
        "NO_REPLY must make no body call"
    );
    assert!(driver.observations().iter().all(|o| !matches!(
        o.call,
        DriverCall::Send | DriverCall::Edit | DriverCall::Replace
    )));
}

#[tokio::test]
async fn i8117_non_no_reply_and_unknown_evidence_preserve_full_body() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    for terminal in ["full", "missing", "ambiguous"] {
        let body = "보고 메시지\n[tool]\n완료: 인용 `NO_REPLY`는 정상 결과입니다.";
        let mut driver =
            TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 0).with_body(body.into());
        pin(&mut driver.inflight, terminal);
        assert!(
            driver
                .shared
                .ui
                .placeholder_live_events
                .set_session_panel_lifecycle_event(
                    ChannelId::new(DRIVER_CHANNEL_ID),
                    Some("fixture-session-nonce"),
                    "session_fresh",
                    &json!({"provider_session_id":"fixture-provider-session","tmux_reused":false}),
                )
        );
        let (ctx, state) = driver.parts();
        let output = adk_test_support::test_support::wait::await_within(
            run_terminal_outcome_delivery(ctx, state),
            adk_test_support::test_support::wait::WAIT_CAP,
        )
        .await;
        assert!(output.terminal_delivery_committed);
        assert_eq!(
            *driver.published_bodies.lock().unwrap(),
            vec![body.to_string()]
        );
    }
}
