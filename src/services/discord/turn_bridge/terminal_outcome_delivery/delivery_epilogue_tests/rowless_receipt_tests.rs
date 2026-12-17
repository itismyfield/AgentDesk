//! Drive the production terminal boundary with a real source file and receipt.

pub(crate) use super::super::rowless_receipt_test_support::{receipt_parts, run, run_postlude};
use super::*;
use crate::services::session_host;

mod preloop_cleanup_tests;
use crate::services::{
    agent_protocol::RuntimeHandoffKind,
    discord::{inflight, outbound::delivery_record as dr},
};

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
async fn exact_receipt_rowless_terminal_uncovered_or_stale_still_publishes_5521() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    for case in [
        "uncovered",
        "stale",
        "nonce",
        "no_receipt",
        "no_range",
        "no_source_session",
        "empty_range",
        "reversed",
    ] {
        let driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 1);
        let (mut ctx, mut state, mut receipt) = receipt_parts(&driver, ProviderKind::Codex);
        let mut degenerate = None;
        match case {
            "uncovered" => receipt.range.1 -= 1,

            "nonce" => receipt.turn_nonce.push_str("-other"),
            "no_range" => ctx.codex_tui_terminal_range = None,
            "no_source_session" => state.inflight_state.tmux_session_name = None,
            "empty_range" | "reversed" => {
                let range = if case == "empty_range" {
                    (0, 0)
                } else {
                    (64, 0)
                };
                ctx.codex_tui_terminal_range.as_mut().unwrap().source.range = range;
                let mut source = receipt.clone();
                source.range = range;
                degenerate = Some(dr::ConfirmedDeliveryReceipt {
                    source,
                    delivery_channel_id: DRIVER_CHANNEL_ID,
                    message_id: DRIVER_CURRENT_MSG_ID,
                });
            }
            _ => {}
        }
        if case != "no_receipt" {
            dr::record_current_pinned_delivery(&receipt, DRIVER_CURRENT_MSG_ID).unwrap();
        }
        if let Some(degenerate) = degenerate {
            // Writers reject degenerate ranges, so store one raw: only read-side
            // source authority may keep a same-shape stored receipt from being proof.
            let path = dr::delivery_record_path(&ProviderKind::Codex, DRIVER_CHANNEL_ID).unwrap();
            let _lock = dr::lock_record_path(&path).unwrap();
            let mut record = dr::read_record_at(&path).unwrap_or_default();
            record.confirmed_deliveries.push(degenerate.clone());
            std::fs::write(&path, serde_json::to_string(&record).unwrap()).unwrap();
            assert!(
                dr::read_record(&ProviderKind::Codex, DRIVER_CHANNEL_ID)
                    .is_some_and(|record| record.confirmed_deliveries.contains(&degenerate)),
                "{case}: degenerate receipt must be stored"
            );
        }
        if case == "stale" {
            let generation = session_host::session_temp_path(DRIVER_TMUX_SESSION, "generation");
            filetime::set_file_mtime(
                generation,
                filetime::FileTime::from_unix_time(1_700_552_200, 1),
            )
            .unwrap();
        }
        let output = run(ctx, state).await;
        assert!(
            driver.completed_publications() > 0,
            "{case}: unknown is not delivered proof"
        );
        assert!(
            output.terminal_delivery_committed,
            "{case}: legitimate legacy delivery remains available"
        );
    }
}

#[tokio::test]
async fn exact_receipt_rowless_terminal_custody_long_partial_ack_survives_retry_5521() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let driver = TerminalDeliveryDriver::new(ReplaceBehaviour::FailSecondPostOnce, 1)
        .with_body("long answer ".repeat(700));
    let (mut ctx, mut state, _) = receipt_parts(&driver, ProviderKind::Codex);
    state.inflight_state.runtime_kind = Some(RuntimeHandoffKind::ProcessBackend);
    let expected_chunks =
        crate::services::discord::formatting::split_message(&state.full_response).len();
    assert!(expected_chunks > 2);
    let mut successor = state.inflight_state.clone();
    successor.turn_nonce = Some("successor".into());
    inflight::save_inflight_state(&successor).unwrap();
    ctx.codex_tui_terminal_range = None;
    let output = run(ctx, state).await;
    run_postlude(&driver, output, false, false).await;
    assert!(drain_custody(&driver).await.is_err());
    let records = custody_records(&driver);
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0]["payload"]["delivery_receipts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(driver.completed_publications(), 1);
    assert_eq!(drain_custody(&driver).await.unwrap(), 1);
    assert_eq!(
        driver.completed_publications(),
        expected_chunks,
        "ACKed first chunk must not be re-POSTed"
    );
    assert!(custody_records(&driver).is_empty());
    assert!(
        driver
            .observations()
            .iter()
            .all(|o| o.call == DriverCall::Send)
    );
    assert_eq!(
        inflight::load_inflight_state_read_only(&ProviderKind::Codex, DRIVER_CHANNEL_ID)
            .unwrap()
            .turn_nonce,
        successor.turn_nonce
    );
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

/// Parks context-overflow guidance for a TUI turn at a foreign anchor.
async fn park_tui_guidance(behaviour: ReplaceBehaviour) -> TerminalDeliveryDriver {
    let driver = TerminalDeliveryDriver::new(behaviour, 1);
    let (mut ctx, state, _) = receipt_parts(&driver, ProviderKind::Codex);
    let held = bridge_delivery_lease_for_inflight(
        &driver.shared,
        ctx.watcher_owner_channel_id,
        driver.shared.restart.current_generation,
        &state.inflight_state,
        ctx.tmux_last_offset,
    );
    assert!(matches!(held, BridgeLeaseAcquire::Held(_)));
    let mut successor = state.inflight_state.clone();
    successor.turn_nonce = Some("successor".into());
    inflight::save_inflight_state(&successor).unwrap();
    ctx.bridge_output_owner = None;
    ctx.is_prompt_too_long = true;
    let output = run(ctx, state).await;
    assert!(matches!(
        output.outcome,
        TerminalOutcomeDeliveryOutcome::DeferredToCustody { .. }
    ));
    run_postlude(&driver, output, false, false).await;
    drop(held);
    driver
}

/// A notice Discord permanently refuses settles; its record is archived and frees the channel.
#[tokio::test]
async fn foreign_anchor_tui_guidance_refused_settles_without_holding_channel() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let driver = park_tui_guidance(ReplaceBehaviour::ForbiddenNotice).await;
    let retained = crate::services::discord::terminal_delivery_custody::drain_for_test(
        |mut payload, checkpoint| {
            let (shared, gateway) = (driver.shared.clone(), driver.gateway.clone());
            async move {
                let _ = super::super::foreign_terminal_handoff::resume_payload_with_gateway(
                    &shared,
                    gateway.as_ref(),
                    &mut payload,
                    &checkpoint,
                )
                .await
                .unwrap();
                // Replay a refusal retained by the store before notice attempts were tracked.
                payload
                    .as_object_mut()
                    .unwrap()
                    .remove("notice_post_attempted");
                (payload, Ok(false))
            }
        },
    )
    .await
    .unwrap();
    assert_eq!(retained, 0);
    assert_eq!(
        custody_records(&driver)[0]["payload"]["archive_on_settle"],
        true
    );
    assert_eq!(drain_custody(&driver).await.unwrap(), 1);
    assert_eq!(driver.notice_nonces.lock().unwrap().len(), 1);
    assert_eq!(driver.completed_publications(), 0);
    assert!(custody_records(&driver).is_empty());
    assert_eq!(
        crate::services::discord::terminal_delivery_custody::retains_channel(DRIVER_CHANNEL_ID),
        Ok(false),
        "the next input and host start must not wait on a refused notice"
    );
    let archive = driver
        ._temp
        .path()
        .join("runtime/discord_terminal_delivery_custody/archived");
    assert_eq!(std::fs::read_dir(archive).unwrap().count(), 1);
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

/// Replay retires TUI custody and leaves the successor's input alone.
#[tokio::test]
async fn o_delegated_foreign_custody_follows_destination_membership() {
    use crate::services::agent_protocol::RuntimeHandoffKind::{
        ClaudeTui, CodexTui, ProcessBackend,
    };
    use crate::services::discord::terminal_delivery_custody;
    let (a, b) = (DRIVER_CHANNEL_ID, DRIVER_CHANNEL_ID + 100);
    // (recorded kind, parked owner, listed channel, posts, held)
    let cases = [
        (Some(CodexTui), b, Some(b), 0, false),
        (Some(ClaudeTui), a, None, 0, false),
        (Some(CodexTui), b, Some(a), 0, false),
        (None, a, Some(a), 0, true),
        (Some(ProcessBackend), a, Some(b), 1, false),
        // A plain agy CLI turn has no managed tmux runtime kind.
        (None, a, None, 1, false),
    ];
    for (kind, owner, listed, posts, held_identity) in cases {
        let name = format!("{kind:?} owner={owner} listed={listed:?}");
        let provider = match (kind, listed) {
            (Some(ClaudeTui), _) => ProviderKind::Claude,
            (None, None) => ProviderKind::Antigravity,
            _ => ProviderKind::Codex,
        };
        let driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 1);
        let (mut ctx, mut state, _) = receipt_parts(&driver, provider.clone());
        state.inflight_state.runtime_kind = kind;
        ctx.watcher_owner_channel_id = ChannelId::new(owner);
        let held = bridge_delivery_lease_for_inflight(
            &driver.shared,
            ctx.watcher_owner_channel_id,
            driver.shared.restart.current_generation,
            &state.inflight_state,
            ctx.tmux_last_offset,
        );
        assert!(matches!(held, BridgeLeaseAcquire::Held(_)), "{name}");
        let mut successor = state.inflight_state.clone();
        successor.turn_nonce = Some("successor".into());
        inflight::save_inflight_state(&successor).unwrap();
        ctx.bridge_output_owner = None;
        let output = run(ctx, state).await;
        assert!(
            matches!(
                output.outcome,
                TerminalOutcomeDeliveryOutcome::DeferredToCustody { .. }
            ),
            "{name}"
        );
        run_postlude(&driver, output, false, false).await;
        drop(held);
        assert_eq!(
            terminal_delivery_custody::retains_channel(a),
            Ok(true),
            "{name}"
        );
        let channels = listed.map(|channel| (channel, CodexTui));
        let _o =
            crate::services::tui_o::cutover::test_override::force_channels(channels.as_slice());
        let settled = drain_custody(&driver).await.unwrap();
        assert_eq!(driver.completed_publications(), posts, "{name}");
        assert_eq!(settled, usize::from(!held_identity), "{name}");
        assert_eq!(
            terminal_delivery_custody::retains_channel(a),
            Ok(held_identity),
            "{name}: the successor must not inherit settled custody"
        );
        assert_eq!(
            inflight::load_inflight_state_read_only(&provider, a)
                .unwrap()
                .turn_nonce,
            successor.turn_nonce,
            "{name}: successor row"
        );
        if posts == 0 {
            assert!(driver.observations().is_empty(), "{name}: no Discord write");
            assert!(
                dr::read_record(&provider, a).is_none_or(|r| r.confirmed_deliveries.is_empty()),
                "{name}: no receipt"
            );
        }
    }
}
