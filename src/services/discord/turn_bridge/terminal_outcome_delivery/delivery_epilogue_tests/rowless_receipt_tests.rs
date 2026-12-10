//! Drive the production terminal boundary with a real source file and receipt.

pub(crate) use super::super::rowless_receipt_test_support::{run, run_postlude};
use super::*;

#[cfg(test)]
mod pg_tests;
mod preloop_cleanup_tests;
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
            let generation =
                crate::services::tmux_common::session_temp_path(DRIVER_TMUX_SESSION, "generation");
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

/// A pre-deploy TUI custody with a partial ACK keeps it, archived, without proving the whole source.
#[tokio::test]
async fn retired_tui_custody_archives_partial_ack_without_full_receipt() {
    use super::super::rowless_receipt::{self, TerminalReceiptDisposition};
    for keep_admitted in [true, false] {
        let name = format!("admitted={keep_admitted}");
        let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
        let driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 1)
            .with_body("long answer ".repeat(700));
        let (mut ctx, state, source) = receipt_parts(&driver, ProviderKind::Codex);
        assert!(
            crate::services::discord::formatting::split_message(&state.full_response).len() > 1
        );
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
        let (range, local, response) = (
            ctx.codex_tui_terminal_range.clone(),
            state.inflight_state.clone(),
            state.full_response.clone(),
        );
        let (anchor, owner, offset) = (
            ctx.current_msg_id,
            ctx.watcher_owner_channel_id,
            ctx.tmux_last_offset,
        );
        let output = run(ctx, state).await;
        run_postlude(&driver, output, false, false).await;
        drop(held);
        let first_ack = DRIVER_FALLBACK_ANCHOR_MSG_ID + 100;
        let settled = crate::services::discord::terminal_delivery_custody::drain_for_test(
            |mut payload, checkpoint| {
                let (shared, gateway) = (driver.shared.clone(), driver.gateway.clone());
                // The old binary checkpointed the first chunk's ACK before it stopped.
                payload["delivery_receipts"] = serde_json::json!([first_ack]);
                if !keep_admitted {
                    payload["admitted"] = serde_json::Value::Null;
                }
                async move {
                    let outcome =
                        super::super::foreign_terminal_handoff::resume_payload_with_gateway(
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
        .unwrap();
        assert_eq!(settled, 1, "{name}");
        assert_eq!(
            driver.completed_publications(),
            0,
            "{name}: no TUI body replay"
        );
        assert!(custody_records(&driver).is_empty(), "{name}");
        let archive = driver
            ._temp
            .path()
            .join("runtime/discord_terminal_delivery_custody/archived");
        let archived: Vec<serde_json::Value> = std::fs::read_dir(archive)
            .unwrap()
            .map(|entry| {
                serde_json::from_str(&std::fs::read_to_string(entry.unwrap().path()).unwrap())
                    .unwrap()
            })
            .collect();
        assert_eq!(archived.len(), 1, "{name}");
        assert_eq!(
            archived[0]["payload"]["delivery_receipts"],
            serde_json::json!([first_ack]),
            "{name}: the real partial ACK outlives the drained record"
        );
        assert!(
            !dr::historical_pinned_delivery_exists(&source, first_ack),
            "{name}: one chunk is not a receipt for the whole source"
        );
        let decision = rowless_receipt::decision(rowless_receipt::ReceiptDecisionInput {
            provider: &ProviderKind::Codex,
            channel_id: ChannelId::new(DRIVER_CHANNEL_ID),
            current_msg_id: anchor,
            watcher_owner_channel_id: owner,
            entry_was_rowless: true,
            codex_tui_terminal_range: range.as_ref(),
            tmux_last_offset: offset,
            inflight_state: &local,
            full_response: &response,
        });
        assert_ne!(
            decision,
            TerminalReceiptDisposition::AlreadyDelivered,
            "{name}"
        );
    }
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

/// Context-overflow guidance parked at a foreign anchor still reaches a TUI channel.
#[tokio::test]
async fn foreign_anchor_tui_prompt_too_long_guidance_is_posted() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let driver = park_tui_guidance(ReplaceBehaviour::Edited).await;
    assert_eq!(drain_custody(&driver).await.unwrap(), 1);
    assert_eq!(
        driver.completed_publications(),
        1,
        "guidance is not a TUI answer"
    );
    #[cfg(unix)]
    assert!(
        driver
            .observations()
            .iter()
            .any(|o| o.call == DriverCall::Send && o.content.contains("/compact")),
        "{:?}",
        driver.observations()
    );
    assert!(custody_records(&driver).is_empty());
}

#[tokio::test]
async fn foreign_anchor_tui_guidance_does_not_repost_after_nonce_expiry() {
    use std::future::{Future, poll_fn};
    use std::task::Poll;

    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let driver = park_tui_guidance(ReplaceBehaviour::LoseFirstNoticeAck).await;
    let mut attempt = Box::pin(drain_custody(&driver));
    poll_fn(|cx| {
        assert!(attempt.as_mut().poll(cx).is_pending());
        if driver.completed_publications() == 1 {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
    drop(attempt);
    assert_eq!(driver.completed_publications(), 1);
    assert_eq!(
        custody_records(&driver)[0]["payload"]["delivery_receipts"],
        serde_json::json!([])
    );
    assert_eq!(drain_custody(&driver).await.unwrap(), 1);
    assert_eq!(
        driver.completed_publications(),
        1,
        "the expired nonce does not deduplicate another POST"
    );
    assert!(custody_records(&driver).is_empty());
}

#[tokio::test]
async fn foreign_anchor_tui_legacy_snapshot_posts_only_guidance() {
    use crate::services::discord::terminal_delivery_custody;
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let driver = park_tui_guidance(ReplaceBehaviour::Edited).await;
    let mut guidance = custody_records(&driver)[0]["payload"].clone();
    guidance.as_object_mut().unwrap().remove("notice");
    let mut answer = guidance.clone();
    answer["full_response"] = serde_json::json!("Here is a normal answer about `/compact`.");
    answer["delivery_body"] = answer["full_response"].clone();
    assert_eq!(drain_custody(&driver).await.unwrap(), 1);
    let baseline = driver.completed_publications();
    for (key, payload, expected_posts) in [("answer", answer, 0), ("guidance", guidance, 1)] {
        terminal_delivery_custody::persist(key, &payload)
            .await
            .unwrap();
        assert_eq!(drain_custody(&driver).await.unwrap(), 1, "{key}");
        assert_eq!(
            driver.completed_publications() - baseline,
            expected_posts,
            "{key}"
        );
        assert!(custody_records(&driver).is_empty(), "{key}");
    }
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
        } else {
            let observed = driver.published_census.lock().unwrap();
            assert_eq!(observed.len(), posts, "{name}");
            assert_eq!(observed[0]["site"], "W13", "{name}");
            let mode = if kind.is_some() { "NON_TUI" } else { "UNKNOWN" };
            assert_eq!(observed[0]["binding_mode"], mode, "{name}");
        }
    }
}
