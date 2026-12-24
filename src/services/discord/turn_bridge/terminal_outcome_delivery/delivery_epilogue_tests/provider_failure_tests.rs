//! A turn that ends on a provider error, at the terminal delivery: the bridge's failure notice is
//! shown and marked failed on O's channel as on a Legacy one, and only a confirmed replace counts.

// Positive delivery needs Unix transcript identity and the directory-fsync-backed OStore.
#![cfg(unix)]

use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
use crate::services::discord::turn_bridge::status_panel::provider_failure::PROVIDER_FAILURE_SUMMARY;
use crate::services::tui_o::cutover::test_override;
use crate::services::tui_o::store::{Initialized, OStore, StoreConfig};

/// A user message id the reaction view treats as a real Discord message.
const USER: u64 = 1_430_000_000_000_000_001;

fn notice() -> String {
    crate::services::discord::formatting::owner_error_response(
        &format!("{PROVIDER_FAILURE_SUMMARY}\n같은 요청을 다시 시도해 주세요."),
        "Error: herdr launch did not complete: evidence EnvUnreadable",
    )
}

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

struct Case {
    o: bool,
    transport_error: bool,
    body: String,
    consumed: bool,
    footer: bool,
    replace: ReplaceBehaviour,
}

struct Seen {
    output: TerminalOutcomeDeliveryOutput,
    calls: Vec<DriverCall>,
    added: Vec<char>,
}

async fn deliver(case: &Case) -> Seen {
    let mut driver = TerminalDeliveryDriver::new(case.replace, 0).with_body(case.body.clone());
    driver.inflight.runtime_kind = Some(ClaudeTui);
    prove_claude_input(driver._temp.path(), &mut driver.inflight);
    inflight::save_inflight_state(&driver.inflight).expect("seed the Claude TUI row");
    let selected = [(DRIVER_CHANNEL_ID, ClaudeTui)];
    let _o = test_override::force_channels(if case.o { &selected[..] } else { &[] });
    seed_o_store();
    let (mut ctx, mut state) = driver.parts();
    ctx.transport_error = case.transport_error;
    ctx.user_msg_id = Some(MessageId::new(USER));
    ctx.single_message_panel_footer_mode = case.footer;
    state.terminal_full_replay_cleanup_msg_ids.clear();
    if case.consumed {
        state.response_sent_offset = state.full_response.len();
    }
    let output = tokio::time::timeout(DRIVER_TIMEOUT, run_terminal_outcome_delivery(ctx, state))
        .await
        .expect("terminal outcome delivery must not hang");
    let added = driver
        .shared
        .turn_view_reconciler
        .ops()
        .into_iter()
        .filter(|op| op.add && op.target.message_id.get() == USER)
        .map(|op| op.emoji)
        .collect();
    let calls = driver.observations().into_iter().map(|o| o.call).collect();
    Seen {
        output,
        calls,
        added,
    }
}

/// A notice whose replace fails is not delivered: nothing is committed or marked, and the turn
/// stays for the existing retry.
#[tokio::test]
async fn provider_failure_notice_replace_failure_is_not_a_delivery() {
    for consumed in [false, true] {
        let seen = deliver(&Case {
            o: true,
            transport_error: true,
            body: notice(),
            consumed,
            footer: false,
            replace: ReplaceBehaviour::Failed,
        })
        .await;
        let output = &seen.output;
        assert_eq!(seen.calls, [DriverCall::Replace], "consumed={consumed}");
        assert!(!output.terminal_delivery_committed, "consumed={consumed}");
        assert!(
            !output.status_panel_terminal_committed,
            "consumed={consumed}"
        );
        assert!(
            output.preserve_inflight_for_cleanup_retry,
            "consumed={consumed}"
        );
        assert!(
            seen.added.is_empty(),
            "consumed={consumed}: {:?}",
            seen.added
        );
    }
}

#[tokio::test]
async fn i9075_terminal_outcome_delivery_tmux_quota_is_owned_by_o() {
    use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
    use crate::services::agent_protocol::{RuntimeHandoffKind::CodexTui, StreamMessage};
    use crate::services::codex_tui::rollout_tail::tail_rollout_file_from_offset;
    use crate::services::discord::turn_presence::activity::tests::{BindingRoot, log_turn_source};
    use crate::services::provider::{
        ReadOutputResult, cancel_token_claude_interrupt::HerdrTurnStart,
    };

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
        session_host::session_temp_path(DRIVER_TMUX_SESSION, "host_kind"),
        "herdr",
    )
    .unwrap();
    let _binding = BindingRoot::enter(driver._temp.path());
    let nonce = "9075".repeat(8);
    log_turn_source(
        &state.provider,
        DRIVER_CHANNEL_ID,
        DRIVER_TMUX_SESSION,
        &nonce,
        &path,
    );
    let owner = HostedOwner {
        provider: state.provider.as_str().into(),
        discord_token_hash: driver.shared.token_hash.clone(),
        channel_id: DRIVER_CHANNEL_ID.to_string(),
        logical_key: DRIVER_TMUX_SESSION.into(),
        owner_node: "node".into(),
        runtime_root: driver._temp.path().display().to_string(),
    };
    let turn = state
        .cancel_token
        .prepare_herdr_interrupt(state.provider.clone(), &owner);
    state
        .cancel_token
        .bind_unmanaged_session_name(DRIVER_TMUX_SESSION);
    assert!(turn.record_turn_start(HerdrTurnStart {
        execution_nonce: nonce,
        source: path.clone(),
        file: None,
        offset: 0,
        submitted_at: None,
    }));
    assert!(
        crate::services::discord::mailbox_try_start_turn(
            &driver.shared,
            ctx.channel_id,
            state.cancel_token.clone(),
            UserId::new(1),
            MessageId::new(DRIVER_USER_MSG_ID),
        )
        .await
    );
    let (tx, rx) = std::sync::mpsc::channel();
    let ReadOutputResult::Completed { offset } = tail_rollout_file_from_offset(
        &path,
        0,
        Some("quota-session"),
        tx,
        Some(state.cancel_token.clone()),
        || true,
        None,
    )
    .unwrap() else {
        panic!("the quota record ends the turn")
    };
    let frame = rx
        .try_iter()
        .find(|frame| matches!(frame, StreamMessage::CodexTuiTerminalDone { .. }))
        .unwrap();
    let (message, range, _, _) = row
        .admit_tui_terminal_frame(
            &mut baseline,
            &expected,
            true,
            (&driver.shared, &state.cancel_token),
            "",
            frame,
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
    ctx.tmux_last_offset = Some(offset);
    ctx.transport_error = true;
    ctx.transcript_terminal_error = true;
    let summary = crate::services::turn_summary_line::quota_summary(
        state.provider.display_name(),
        &message,
        &stderr,
        None,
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
