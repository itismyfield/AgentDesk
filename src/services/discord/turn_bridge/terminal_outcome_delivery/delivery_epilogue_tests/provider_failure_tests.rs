#![cfg(unix)]

use super::*;
use crate::services::tui_o::cutover::test_override;
use crate::services::tui_o::store::{Initialized, OStore, StoreConfig};

fn seed_o_store() {
    let root = crate::config::runtime_root().expect("runtime root");
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, &root);
    let store = store.unwrap().expect("store enabled");
    let at = chrono::Utc::now();
    let init = |channel| {
        Ok(Initialized {
            initial_binding_seq: None,
            policy_parent: None,
            channel,
            sources: Vec::new(),
            initial_anchor: 7,
            build_digest: "provider-failure".into(),
            at,
        })
    };
    store
        .begin_fixture_era(&[DRIVER_CHANNEL_ID], at, init)
        .unwrap();
}

#[tokio::test]
async fn i9075_terminal_outcome_delivery_tmux_quota_is_owned_by_o() {
    use crate::services::agent_protocol::{RuntimeHandoffKind::CodexTui, StreamMessage};
    use crate::services::codex_tui::rollout_tail::tail_warm_followup_rollout_for_tmux;

    let driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 0);
    let _o = test_override::force_channels(&[(DRIVER_CHANNEL_ID, CodexTui)]);
    seed_o_store();
    let (mut ctx, mut state) = driver.parts();
    state.provider = ProviderKind::Codex;
    let row = &mut state.inflight_state;
    row.provider = state.provider.as_str().into();
    row.runtime_kind = Some(CodexTui);
    row.turn_start_offset = Some(0);
    row.turn_nonce = state.cancel_token.turn_nonce().map(str::to_owned);
    row.session_id = Some("quota-session".into());
    inflight::save_inflight_state(row).unwrap();
    let expected = inflight::InflightTurnIdentity::from_state(row);
    let mut baseline = row.clone();
    let path = driver._temp.path().join("quota.jsonl");
    std::fs::write(
        &path,
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/tui_input/codex-task-complete-error.jsonl"
        )),
    )
    .unwrap();
    std::fs::write(
        session_host::session_temp_path(DRIVER_TMUX_SESSION, "generation"),
        "1",
    )
    .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let tail = tail_warm_followup_rollout_for_tmux(
        &path,
        0,
        "quota-session",
        tx,
        Some(state.cancel_token.clone()),
        || true,
        DRIVER_TMUX_SESSION,
        &state.user_text_owned,
    )
    .unwrap();
    let (message, range, _, _) = row
        .admit_tui_terminal_frame(
            &mut baseline,
            &expected,
            true,
            (&driver.shared, &state.cancel_token),
            "",
            rx.try_recv().unwrap(),
        )
        .await
        .unwrap();
    let StreamMessage::Error {
        message, stderr, ..
    } = message
    else {
        panic!("expected quota failure")
    };
    assert_eq!(
        bridge_o_body_peek_decision(ctx.channel_id, row, true),
        Ok(true)
    );
    assert_eq!(
        row.tui_terminal_error.as_ref().unwrap().code,
        "usage_limit_exceeded"
    );
    assert_eq!(
        row.tui_terminal_error,
        inflight::load_inflight_state(&state.provider, DRIVER_CHANNEL_ID)
            .unwrap()
            .tui_terminal_error
    );
    ctx.codex_tui_terminal_range = range;
    ctx.tmux_last_offset = Some(tail.final_offset);
    ctx.transport_error = true;
    ctx.transcript_terminal_error = true;
    let summary = crate::services::turn_summary_line::quota_summary(
        state.provider.display_name(),
        &message,
        &stderr,
        None,
        || None,
    )
    .unwrap();
    state.full_response =
        crate::services::discord::formatting::owner_error_response(&summary, &message);
    let output = rowless_receipt_test_support::run(ctx, state).await;
    assert!(output.provider_failure && output.terminal_delivery_committed);
    assert_eq!(driver.completed_publications(), 0);
}
