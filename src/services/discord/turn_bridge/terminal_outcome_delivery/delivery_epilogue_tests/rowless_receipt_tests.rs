//! Drive the production terminal boundary with a real source file and receipt.

pub(crate) use super::super::rowless_receipt_test_support::{run, run_postlude};
use super::recovery_retry_guard_tests as summary_assertions;
use super::*;

#[cfg(test)]
mod pg_tests;
use crate::services::{
    agent_protocol::RuntimeHandoffKind,
    discord::{
        inflight::{self, CodexRange, InflightTurnIdentity},
        outbound::delivery_record as dr,
    },
    tui_prompt_dedupe::{self, TuiRuntimeBinding},
};

fn receipt_parts(
    driver: &TerminalDeliveryDriver,
    provider: ProviderKind,
) -> (
    TerminalOutcomeDeliveryContext,
    TerminalOutcomeDeliveryState,
    dr::ExactJsonlSourceIdentity,
) {
    let (mut ctx, mut state) = driver.parts();
    let rollout = driver._temp.path().join("receipt-rollout.jsonl");
    std::fs::write(&rollout, [b'x'; 64]).unwrap();
    let rollout = std::fs::canonicalize(rollout).unwrap();
    let tmux = DRIVER_TMUX_SESSION;
    let runtime_kind = if provider == ProviderKind::Codex {
        RuntimeHandoffKind::CodexTui
    } else {
        RuntimeHandoffKind::ClaudeTui
    };
    crate::services::codex_tui::session::write_codex_tui_rollout_marker_with_start_offset(
        tmux,
        &rollout,
        Some("receipt-session"),
        Some(0),
    )
    .unwrap();
    let binding = TuiRuntimeBinding {
        runtime_kind,
        output_path: rollout.display().to_string(),
        relay_output_path: None,
        input_fifo_path: None,
        session_id: Some("receipt-session".into()),
        last_offset: 64,
        relay_last_offset: None,
    };
    tui_prompt_dedupe::register_tmux_runtime_binding(tmux, binding.clone());
    let generation = crate::services::tmux_common::session_temp_path(tmux, "generation");
    std::fs::write(&generation, "g").unwrap();
    filetime::set_file_mtime(
        &generation,
        filetime::FileTime::from_unix_time(1_700_552_100, 1),
    )
    .unwrap();
    let local = &mut state.inflight_state;
    local.provider = provider.as_str().into();
    local.runtime_kind = Some(runtime_kind);
    local.turn_start_offset = Some(0);
    local.last_offset = 64;
    local.turn_nonce = Some("receipt-nonce".into());
    local.session_id = Some("receipt-session".into());
    local.output_path = Some(rollout.display().to_string());
    if provider == ProviderKind::Claude {
        prove_claude_input(driver._temp.path(), local);
    }
    let handoff_end = std::fs::metadata(&rollout).unwrap().len();
    local.last_offset = handoff_end;
    if provider == ProviderKind::Claude {
        // The rowless source contract observes the later relay rehydration; input proof was sealed first.
        let mut rehydrated = binding;
        rehydrated.last_offset = handoff_end;
        tui_prompt_dedupe::register_tmux_runtime_binding(tmux, rehydrated);
    }
    let source = dr::ExactJsonlSourceIdentity {
        provider: provider.as_str().into(),
        tmux_session_name: tmux.into(),
        turn_nonce: local.turn_nonce.clone().unwrap(),
        range: (0, handoff_end),
        generation_mtime_ns: dr::current_generation_mtime_ns(tmux),
        offset_authority_channel_id: DRIVER_CHANNEL_ID,
        delivery_channel_id: DRIVER_CHANNEL_ID,
    };
    ctx.tmux_last_offset = Some(handoff_end);
    if provider == ProviderKind::Codex {
        ctx.codex_tui_terminal_range = Some(CodexRange::new(
            InflightTurnIdentity::from_state(local),
            state.full_response.clone(),
            rollout.display().to_string(),
            "receipt-session".into(),
            source.clone(),
            None,
        ));
    }
    state.provider = provider;
    // Start with the terminal-owned row absent. The driver's original Claude
    // row is removed as well, so the Claude half exercises the same boundary.
    inflight::clear_inflight_state(&ProviderKind::Claude, DRIVER_CHANNEL_ID);
    (ctx, state, source)
}

#[tokio::test]
async fn exact_receipt_rowless_terminal_dominates_all_publication_branches_5521() {
    for case in [
        "short",
        "long",
        "fallback",
        "cancel",
        "ptl",
        "empty",
        "recovery",
        "headless",
        "owned_recovery",
    ] {
        let body = match case {
            "long" => "chunk ".repeat(1_200),
            "empty" => String::new(),
            _ => DRIVER_BODY.into(),
        };
        let replace = if case == "fallback" {
            ReplaceBehaviour::FallbackAfterEditFailure
        } else {
            ReplaceBehaviour::Edited
        };
        let driver = TerminalDeliveryDriver::new(replace, 1).with_body(body);
        let (mut ctx, mut state, source) = receipt_parts(&driver, ProviderKind::Codex);
        if case == "owned_recovery" {
            ctx.entry_was_rowless = false;
            state.inflight_state.full_response = state.full_response.clone();
            inflight::save_inflight_state(&state.inflight_state).unwrap();
        }
        let receipt_anchor = if case == "owned_recovery" {
            DRIVER_FALLBACK_ANCHOR_MSG_ID
        } else {
            DRIVER_CURRENT_MSG_ID
        };
        dr::record_current_pinned_delivery(&source, receipt_anchor).unwrap();
        ctx.single_message_panel_footer_mode = true;
        ctx.cancelled = case == "cancel";
        ctx.is_prompt_too_long = case == "ptl";
        ctx.recovery_retry = case == "recovery";
        if case == "headless" {
            state.gateway = Arc::new(crate::services::discord::gateway::HeadlessGateway);
        }
        let output = run(ctx, state).await;
        assert!(
            driver.observations().is_empty(),
            "{case}: no send/edit/delete/replace"
        );
        assert_eq!(driver.completed_publications(), 0, "{case}");
        assert!(
            output.terminal_delivery_committed && output.status_panel_terminal_committed,
            "{case}"
        );
        assert!(
            !output.bridge_should_emit_completion,
            "{case}: completion footer must stay untouched"
        );
        assert!(
            !output.preserve_inflight_for_cleanup_retry,
            "{case}: receipt settles the obligation"
        );
        assert!(
            driver.marker(),
            "{case}: current watcher incarnation learns completion"
        );
    }
}

#[tokio::test]
async fn exact_receipt_rowless_terminal_preserves_foreign_anchor_and_successor_5521() {
    let driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 1);
    let (ctx, state, source) = receipt_parts(&driver, ProviderKind::Codex);
    let mut successor = state.inflight_state.clone();
    successor.user_msg_id += 1;
    successor.turn_nonce = Some("successor".into());
    inflight::save_inflight_state(&successor).unwrap();
    dr::record_current_pinned_delivery(&source, DRIVER_FALLBACK_ANCHOR_MSG_ID).unwrap();
    let output = run(ctx, state).await;
    assert!(output.terminal_delivery_committed);
    assert!(
        driver.observations().is_empty(),
        "neither original nor receipt anchor may mutate"
    );
    let fresh =
        inflight::load_inflight_state_read_only(&ProviderKind::Codex, DRIVER_CHANNEL_ID).unwrap();
    assert_eq!(fresh.user_msg_id, successor.user_msg_id);
    assert_eq!(fresh.turn_nonce, successor.turn_nonce);
    assert!(!fresh.terminal_delivery_committed);
}

fn custody_records(driver: &TerminalDeliveryDriver) -> Vec<serde_json::Value> {
    let root = driver
        ._temp
        .path()
        .join("runtime/discord_terminal_delivery_custody");
    std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "json"))
        .map(|entry| serde_json::from_str(&std::fs::read_to_string(entry.path()).unwrap()).unwrap())
        .collect()
}

async fn drain_custody(driver: &TerminalDeliveryDriver) -> Result<usize, String> {
    crate::services::discord::terminal_delivery_custody::drain_for_test(
        |mut payload, checkpoint| {
            let shared = driver.shared.clone();
            let gateway = driver.gateway.clone();
            async move {
                let outcome = super::super::foreign_terminal_handoff::resume_payload_with_gateway(
                    &shared,
                    gateway.as_ref(),
                    &mut payload,
                    &checkpoint,
                )
                .await;
                (payload, outcome)
            }
        },
    )
    .await
}

#[tokio::test]
async fn exact_receipt_rowless_terminal_custody_io_failure_never_completes_5521() {
    let driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 1);
    let (ctx, state, _) = receipt_parts(&driver, ProviderKind::Codex);
    let mut successor = state.inflight_state.clone();
    successor.turn_nonce = Some("successor".into());
    inflight::save_inflight_state(&successor).unwrap();
    std::fs::write(
        driver
            ._temp
            .path()
            .join("runtime/discord_terminal_delivery_custody"),
        "not a directory",
    )
    .unwrap();
    let output = run(ctx, state).await;
    assert!(
        matches!(&output.outcome, TerminalOutcomeDeliveryOutcome::Unresolved { error } if error.contains("custody"))
    );
    assert!(!output.terminal_delivery_committed && !output.bridge_skip_holder_owns_inflight);
    let mut signals = driver.shared.inflight_signals.subscribe();
    run_postlude(&driver, output, false, false).await;
    assert_no_completed_signal(&mut signals);
    assert!(driver.observations().is_empty());
    assert_eq!(
        inflight::load_inflight_state_read_only(&ProviderKind::Codex, DRIVER_CHANNEL_ID)
            .unwrap()
            .turn_nonce,
        successor.turn_nonce
    );
}

fn assert_no_completed_signal(
    signals: &mut tokio::sync::broadcast::Receiver<inflight::InflightSignal>,
) {
    while let Ok(signal) = signals.try_recv() {
        assert!(
            !matches!(signal, inflight::InflightSignal::Completed { .. }),
            "deferred custody must not announce Completed"
        );
    }
}

#[tokio::test]
#[cfg(unix)]
async fn o_capture_probe_is_quiet_but_body_identity_errors_still_alarm() {
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
    use crate::services::tui_o::cutover::{self, BodyClaim, IdentityError};
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .without_time()
        .with_writer(CapturingWriter(buffer.clone()))
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let channel = DRIVER_CHANNEL_ID;
    assert_eq!(
        cutover::peek_o_owns_tui_output_for_channel_quiet(channel, Some(CodexTui)),
        Err(IdentityError::MissingSnapshot)
    );
    assert!(buffer.lock().unwrap().is_empty());
    let sent = std::cell::Cell::new(false);
    let result =
        cutover::claim_then_send(Some(BodyClaim::new(channel, Some(CodexTui))), || async {
            sent.set(true);
        })
        .await;
    assert_eq!(result, Err(IdentityError::MissingSnapshot));
    assert!(!sent.get());
    assert!(
        String::from_utf8(buffer.lock().unwrap().clone())
            .unwrap()
            .contains("tui_o output identity held")
    );
    buffer.lock().unwrap().clear();
    {
        let _owned = cutover::test_override::force_channels(&[(channel, CodexTui)]);
        let cases = [
            (channel, Some(CodexTui), Ok(true)),
            (channel + 1, None, Ok(false)),
            (channel, None, Err(IdentityError::UnknownKind)),
            (
                channel,
                Some(ClaudeTui),
                Err(IdentityError::KindMismatch {
                    expected: Some(CodexTui),
                    actual: ClaudeTui,
                }),
            ),
        ];
        for (destination, kind, expected) in cases {
            assert_eq!(
                cutover::peek_o_owns_tui_output_for_channel_quiet(destination, kind),
                expected
            );
            assert!(buffer.lock().unwrap().is_empty());
        }
    }
    let _pending = cutover::test_override::force_candidates(&[(channel, CodexTui)]);
    assert_eq!(
        cutover::peek_o_owns_tui_output_for_channel_quiet(channel, Some(CodexTui)),
        Ok(false)
    );
    assert_eq!(
        cutover::peek_o_owns_tui_output_for_channel(channel, Some(CodexTui)),
        Ok(false)
    );
    assert!(buffer.lock().unwrap().is_empty());
}

/// The panel a two-message turn opens before O posts its body.
const KEPT_PANEL: u64 = 4_000_000;

/// A two-message turn through the real postlude, then a body O posts once the turn has closed:
/// the panel the channel keeps and the gateway calls from the postlude on.
async fn complete_then_late_o_body(o_channel: bool) -> (Option<u64>, Vec<DriverCall>) {
    use crate::services::discord::status_panel_singleton_store as singleton;
    use crate::services::tui_o::{cutover::test_override, writer::deliver};
    use RuntimeHandoffKind::ClaudeTui;
    const LATE_BODY: u64 = 4_500_000;
    struct SeparatePanel;
    impl Drop for SeparatePanel {
        fn drop(&mut self) {
            crate::services::discord::turn_bridge::single_message_footer::SEPARATE_PANEL_FOR_TESTS
                .set(false);
        }
    }
    crate::services::discord::turn_bridge::single_message_footer::SEPARATE_PANEL_FOR_TESTS
        .set(true);
    let _separate = SeparatePanel;
    let mut driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 0);
    let ui = &mut Arc::get_mut(&mut driver.shared).expect("fresh driver").ui;
    ui.two_message_panel_enabled = true;
    (
        driver.inflight.runtime_kind,
        driver.inflight.status_message_id,
    ) = (Some(ClaudeTui), Some(KEPT_PANEL));
    prove_claude_input(driver._temp.path(), &mut driver.inflight);
    inflight::save_inflight_state(&driver.inflight).expect("seed the two-message row");
    let token = driver.shared.token_hash.clone();
    let channel = DRIVER_CHANNEL_ID;
    singleton::bind_if_owned(&ProviderKind::Claude, &token, channel, KEPT_PANEL, None).unwrap();
    let _mailbox = driver.shared.mailbox(ChannelId::new(channel));
    let owned = [(channel, ClaudeTui)];
    let _o = test_override::force_channels(&owned[..usize::from(o_channel)]);
    driver.posted_restart_serialization = Some(deliver::forget_posted_for_tests(channel));
    let (ctx, state) = driver.parts();
    let output = run(ctx, state).await;
    assert!(output.terminal_delivery_committed);
    let from = driver.observations().len();
    run_postlude(&driver, output, false, false).await;
    let root = crate::services::discord::runtime_store::discord_inflight_root().unwrap();
    let _ = std::fs::remove_file(inflight::inflight_state_path(
        &root,
        &ProviderKind::Claude,
        channel,
    ));
    deliver::note_posted_for_tests(channel, LATE_BODY);
    // Well past the quiet time and polls a panel re-post below that body would take.
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    let calls = driver.observations()[from..]
        .iter()
        .map(|o| o.call)
        .collect();
    let panel = singleton::load(&ProviderKind::Claude, &token, channel).map(|b| b.panel_message_id);
    summary_assertions::assert_panel_completion_publications(&driver, o_channel);
    (panel, calls)
}
