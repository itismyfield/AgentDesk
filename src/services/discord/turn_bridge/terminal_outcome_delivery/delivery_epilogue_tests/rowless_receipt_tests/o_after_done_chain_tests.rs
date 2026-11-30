//! An O channel's Claude TUI turn from the after-Done watcher handoff to its completed panel,
//! and the real bridge's terminal owner for each order the producer's frames can arrive in.

use crate::services::discord::make_shared_data_for_tests;
use crate::services::discord::turn_bridge::terminal_outcome_delivery::delivery_epilogue_test_support::{
    DRIVER_CHANNEL_ID, DRIVER_CURRENT_MSG_ID, DRIVER_TMUX_SESSION, DRIVER_USER_MSG_ID,
    ReplaceBehaviour, TerminalDeliveryDriver,
};
use crate::services::agent_protocol::{RuntimeHandoffKind, StreamMessage};
use crate::services::discord::inflight::{self, InflightTurnState};
use crate::services::memory::TokenUsage;
use crate::services::provider::{CancelToken, ProviderKind};
use poise::serenity_prelude::{ChannelId, MessageId, UserId};
use std::sync::Arc;
use crate::services::discord::turn_bridge::terminal_outcome_delivery::delivery_epilogue_test_support::{
    DRIVER_BODY, DriverCall, drive_bridge_stream_tick, prove_claude_input,
};
use crate::services::discord::turn_bridge::terminal_outcome_delivery::delivery_epilogue_tests::rowless_receipt_tests::{run, run_postlude, run_postlude_for_owner};
use crate::services::discord::turn_bridge::BridgeCompletionSignal;
use crate::services::discord::turn_bridge::terminal_outcome_delivery::TerminalOutcomeDeliveryState;
use crate::services::discord::turn_bridge::WatcherHandoffClaimOutcome;
use crate::services::discord::status_panel_singleton_store as singleton;
use crate::services::discord::turn_bridge::runtime_handoff_loop::{
    RuntimeHandoffLoopContext, RuntimeHandoffLoopMessage, RuntimeHandoffLoopState,
    handle_runtime_handoff_loop_message,
};
use crate::services::discord::turn_bridge::{
    output_lifecycle::classify_bridge_output_owner,
    watcher_handoff::{o_body_needs_bridge_terminal, should_delegate_bridge_relay_to_watcher},
};
use crate::services::tui_o::{cutover::test_override, writer::deliver};
use RuntimeHandoffKind::ClaudeTui;

const PANEL: u64 = 4_000_000;
const LATE_BODY: u64 = 4_500_000;
const REST_BASE: u64 = 4_600_000;

struct SeparatePanel;

impl Drop for SeparatePanel {
    fn drop(&mut self) {
        crate::services::discord::turn_bridge::single_message_footer::SEPARATE_PANEL_FOR_TESTS
            .set(false);
    }
}

/// The real handoff after Done, then the bridge decision it leaves: (delegated, claim outcome).
async fn hand_off_after_done(
    driver: &TerminalDeliveryDriver,
    state: &mut TerminalOutcomeDeliveryState,
) -> (bool, WatcherHandoffClaimOutcome) {
    let channel_id = ChannelId::new(DRIVER_CHANNEL_ID);
    let transcript = state.inflight_state.output_path.clone().unwrap_or_else(|| {
        driver
            ._temp
            .path()
            .join("driver.jsonl")
            .display()
            .to_string()
    });
    let message = RuntimeHandoffLoopMessage::RuntimeReady {
        handoff: crate::services::agent_protocol::RuntimeHandoff::ClaudeTui {
            transcript_path: transcript,
            tmux_session_name: DRIVER_TMUX_SESSION.to_string(),
            last_offset: 64,
            turn_read: None,
        },
    };
    let (mut ready, mut tmux_last_offset, mut owner) = (false, None, channel_id);
    let (mut standby, mut available, mut pin) = (false, false, None);
    let (mut claim, mut handed_off, mut owns) = (WatcherHandoffClaimOutcome::None, false, false);
    let mut adopted_after_done = false;
    let (mut dirty, mut drain, mut heartbeat) = (false, None, None);
    let actor_nonce = state.inflight_state.turn_nonce.clone();
    let _ = handle_runtime_handoff_loop_message(
        message,
        RuntimeHandoffLoopContext {
            shared_owned: &driver.shared,
            provider: &ProviderKind::Claude,
            channel_id,
            done: true,
            adk_session_name: &None,
            captured_nonce: actor_nonce.as_deref(),
        },
        RuntimeHandoffLoopState {
            terminal_control_ready_observed: &mut ready,
            tmux_last_offset: &mut tmux_last_offset,
            inflight_state: &mut state.inflight_state,
            watcher_owner_channel_id: &mut owner,
            standby_relay_owns_output: &mut standby,
            watcher_relay_available_for_turn: &mut available,
            watcher_delivery_pin: &mut pin,
            watcher_handoff_claim_outcome: &mut claim,
            tmux_handed_off: &mut handed_off,
            watcher_owns_assistant_relay: &mut owns,
            watcher_adopted_after_done: &mut adopted_after_done,
            state_dirty: &mut dirty,
            terminal_control_drain_until: &mut drain,
            last_activity_heartbeat_at: &mut heartbeat,
        },
    )
    .await;
    assert!(owns, "the live watcher takes the session for later input");
    let pending = false;
    let direct = state.gateway.can_deliver_directly();
    let delegated = !o_body_needs_bridge_terminal(
        adopted_after_done,
        &state.full_response,
        channel_id,
        &state.inflight_state,
        direct,
    ) && should_delegate_bridge_relay_to_watcher(
        owns, available, pending, false, false, false, false,
    );
    (delegated, claim)
}

/// One turn whose body O consumed and posts after completion: the panel the channel keeps, the
/// gateway calls from the postlude on and the REST log.
async fn finish_turn(
    headless: bool,
) -> (
    TerminalDeliveryDriver,
    Option<u64>,
    Vec<DriverCall>,
    Option<Vec<(String, u64)>>,
) {
    crate::services::discord::turn_bridge::single_message_footer::SEPARATE_PANEL_FOR_TESTS
        .set(true);
    let _separate = SeparatePanel;
    let mut driver =
        TerminalDeliveryDriver::new_on(make_shared_data_for_tests, ReplaceBehaviour::Edited, 0);
    let ui = &mut Arc::get_mut(&mut driver.shared).expect("fresh driver").ui;
    ui.two_message_panel_enabled = true;
    driver.inflight.runtime_kind = Some(ClaudeTui);
    driver.inflight.status_message_id = Some(PANEL);
    driver.inflight.full_response = driver.body.clone();
    prove_claude_input(driver._temp.path(), &mut driver.inflight);
    inflight::save_inflight_state(&driver.inflight).expect("seed the two-message row");
    let (token, channel) = (driver.shared.token_hash.clone(), DRIVER_CHANNEL_ID);
    singleton::bind_if_owned(&ProviderKind::Claude, &token, channel, PANEL, None).unwrap();
    let _mailbox = driver.shared.mailbox(ChannelId::new(channel));
    let _o = test_override::force_channels(&[(channel, ClaudeTui)]);
    driver.posted_restart_serialization = Some(deliver::forget_posted_for_tests(channel));
    let rest = if headless {
        Some(
            crate::services::discord::shared_state::test_rest::recording_mock(REST_BASE, channel)
                .await,
        )
    } else {
        None
    };

    let (mut ctx, mut state) = driver.parts();
    state.response_sent_offset = state.full_response.len();
    if headless {
        state.gateway = Arc::new(crate::services::discord::gateway::HeadlessGateway);
    }
    let (delegated, claim) = hand_off_after_done(&driver, &mut state).await;
    state.inflight_state = state
        .inflight_state
        .with_live_submission_from(&driver.inflight);
    let owner = classify_bridge_output_owner(false, delegated);
    (
        ctx.bridge_relay_delegated_to_watcher,
        ctx.bridge_output_owner,
    ) = (delegated, owner);
    ctx.watcher_handoff_claim_outcome = claim;
    let output = run(ctx, state).await;
    assert!(
        output.terminal_delivery_committed,
        "the bridge ends the turn"
    );
    let from = driver.observations().len();
    run_postlude_for_owner(&driver, output, false, false, owner).await;
    let root = crate::services::discord::runtime_store::discord_inflight_root().unwrap();
    let path = inflight::inflight_state_path(&root, &ProviderKind::Claude, channel);
    let _ = std::fs::remove_file(path);
    deliver::note_posted_for_tests(channel, LATE_BODY);
    // Well past the quiet time and polls a panel re-post below that body would take.
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    let panel = singleton::load(&ProviderKind::Claude, &token, channel).map(|b| b.panel_message_id);
    let calls = driver.observations()[from..]
        .iter()
        .map(|o| o.call)
        .collect();
    let log = rest.map(|(log, _guard)| log.lock().unwrap().clone());
    drop(driver.posted_restart_serialization.take());
    (driver, panel, calls, log)
}

/// A direct gateway: the postlude completes the panel with one edit under its own id above O's
/// later body, and the bridge posts neither the body nor a second panel.
#[tokio::test]
async fn o_turn_after_done_handoff_completes_its_panel_in_place_on_a_direct_gateway() {
    let (driver, panel, calls, _) = finish_turn(false).await;
    assert_eq!(panel, Some(PANEL));
    assert_eq!(calls, [DriverCall::Edit]);
    let posted = driver.published_bodies.lock().unwrap().clone();
    assert!(
        posted.iter().all(|text| !text.contains(DRIVER_BODY)),
        "{posted:?}"
    );
}

/// An API-injected turn: the completed panel is edited over bot REST under its own id, and no
/// panel is posted or deleted after O's later body.
#[tokio::test]
async fn o_turn_after_done_handoff_completes_its_panel_in_place_on_a_headless_gateway() {
    let (_driver, panel, _, log) = finish_turn(true).await;
    let log = log.expect("REST log");
    assert_eq!(panel, Some(PANEL));
    assert!(log.contains(&("PATCH".into(), PANEL)), "{log:?}");
    assert!(
        log.iter()
            .all(|(method, _)| method != "POST" && method != "DELETE"),
        "{log:?}"
    );
}

const ORDER_BODY: &str = "[E2E:E1:OK]";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Frame {
    Text,
    Done,
    Ready,
}

/// Runs the real bridge over `drains`, each sent once the previous one is saved (its text, else its
/// handoff), and returns the bridge's completion signal and the bodies it posted.
async fn bridge_turn(o_owns: bool, drains: &[&[Frame]]) -> (BridgeCompletionSignal, Vec<String>) {
    use crate::services::discord::turn_bridge::{TurnBridgeContext, spawn_turn_bridge};
    let mut driver =
        TerminalDeliveryDriver::new_on(make_shared_data_for_tests, ReplaceBehaviour::Edited, 0);
    let channel_id = ChannelId::new(DRIVER_CHANNEL_ID);
    driver.inflight.runtime_kind = Some(ClaudeTui);
    inflight::save_inflight_state(&driver.inflight).expect("seed the Claude TUI row");
    let selected = [(DRIVER_CHANNEL_ID, ClaudeTui)];
    let _o = test_override::force_channels(if o_owns { &selected[..] } else { &[] });
    // A connected bot, so the adopted watcher's ownership is what the handoff persists.
    let _gateway =
        crate::services::discord::turn_bridge::runtime_handoff_loop::test_gateway::connect();
    let _rest = crate::services::discord::shared_state::test_rest::recording_mock(
        REST_BASE,
        DRIVER_CHANNEL_ID,
    )
    .await;
    let transcript = driver
        ._temp
        .path()
        .join("driver.jsonl")
        .display()
        .to_string();
    let frame = |frame: Frame| match frame {
        Frame::Text => StreamMessage::Text {
            content: ORDER_BODY.to_string(),
        },
        Frame::Done => StreamMessage::Done {
            result: String::new(),
            session_id: None,
        },
        Frame::Ready => StreamMessage::RuntimeReady {
            handoff: crate::services::agent_protocol::RuntimeHandoff::ClaudeTui {
                transcript_path: transcript.clone(),
                tmux_session_name: DRIVER_TMUX_SESSION.to_string(),
                last_offset: 64,
                turn_read: None,
            },
        },
    };
    let cancel = Arc::new(CancelToken::from_persisted_turn_nonce(
        driver.inflight.turn_nonce.clone(),
    ));
    let user_msg = MessageId::new(DRIVER_USER_MSG_ID);
    assert!(
        crate::services::discord::mailbox_try_start_turn(
            &driver.shared,
            channel_id,
            cancel.clone(),
            UserId::new(1),
            user_msg,
        )
        .await
    );
    let (completion_tx, completion_rx) = tokio::sync::oneshot::channel();
    let bridge = TurnBridgeContext {
        provider: ProviderKind::Claude,
        gateway: driver.gateway.clone(),
        channel_id,
        user_msg_id: Some(user_msg),
        user_text_owned: "driver prompt".to_string(),
        request_owner_name: String::new(),
        role_binding: None,
        adk_session_key: None,
        adk_session_name: None,
        adk_session_info: None,
        adk_cwd: None,
        dispatch_id: None,
        dispatch_kind: None,
        memory_recall_usage: TokenUsage::default(),
        context_window_tokens: 0,
        context_compact_percent: 0,
        current_msg_id: Some(MessageId::new(DRIVER_CURRENT_MSG_ID)),
        response_sent_offset: 0,
        full_response: String::new(),
        tmux_last_offset: None,
        new_session_id: None,
        defer_watcher_resume: false,
        reuse_status_panel_message: false,
        completion_tx: Some(completion_tx),
        is_external_input_tui_direct: false,
        inflight_state: driver.inflight.clone(),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    for message in drains[0] {
        tx.send(frame(*message)).unwrap();
    }
    spawn_turn_bridge(driver.shared.clone(), cancel, rx, bridge);
    for (previous, drain) in drains.iter().zip(&drains[1..]) {
        let saved = |row: InflightTurnState| {
            if previous.contains(&Frame::Text) {
                row.full_response == ORDER_BODY
            } else {
                row.effective_relay_owner_kind() == inflight::RelayOwnerKind::Watcher
            }
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !inflight::load_inflight_state(&ProviderKind::Claude, DRIVER_CHANNEL_ID)
            .is_some_and(saved)
        {
            assert!(
                std::time::Instant::now() < deadline,
                "{previous:?} never saved"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        for message in *drain {
            tx.send(frame(*message)).unwrap();
        }
    }
    drop(tx);
    let signal = tokio::time::timeout(std::time::Duration::from_secs(10), completion_rx)
        .await
        .expect("the bridge ends")
        .expect("completion signal");
    let posted = driver.published_bodies.lock().unwrap().clone();
    (signal, posted)
}

/// On O's channel a watcher adopted after Done leaves the bridge the terminal and O the body,
/// whether the text drains alone or with Done; Legacy posts its own body as before.
#[tokio::test]
async fn o_turn_keeps_the_bridge_terminal_in_either_frame_order() {
    use Frame::{Done, Ready, Text};
    let posts_body = |posted: &[String]| posted.iter().any(|text| text.contains(ORDER_BODY));
    for (order, drains) in [
        ("live", &[&[Text][..], &[Done, Ready][..]][..]),
        ("batch", &[&[Text, Done, Ready][..]][..]),
    ] {
        let (signal, posted) = bridge_turn(true, drains).await;
        assert_eq!(signal, BridgeCompletionSignal::Finalized, "{order}");
        assert!(!posts_body(&posted), "{order}: {posted:?}");
    }
    let (signal, posted) = bridge_turn(false, &[&[Text], &[Done, Ready]]).await;
    assert_eq!(signal, BridgeCompletionSignal::Finalized, "legacy");
    assert!(posts_body(&posted), "legacy: {posted:?}");
}

/// On O's channel a watcher that already relayed the turn before Done still ends it, and so does
/// the watcher of a turn with no text, which has no O body behind it.
#[tokio::test]
async fn o_turn_without_an_after_done_body_stays_delegated() {
    use Frame::{Done, Ready, Text};
    for (case, drains) in [
        ("relayed", &[&[Ready][..], &[Text, Done, Ready][..]][..]),
        ("empty", &[&[Done, Ready][..]][..]),
    ] {
        let (signal, posted) = bridge_turn(true, drains).await;
        assert_eq!(signal, BridgeCompletionSignal::Unresolved, "{case}");
        assert!(
            posted.iter().all(|text| !text.contains(ORDER_BODY)),
            "{case}: {posted:?}"
        );
    }
}

#[tokio::test]
async fn i7441b_o_tick_empty_tail_nonempty_tail_and_after_done_settle_pg() {
    use crate::services::discord::catch_up::classification_order_tests::i7441_tests::assert_aged_delivery_settled;
    use crate::services::discord::outbound::o_delivery_evidence::tests::Fixture;
    for mode in 0..3 {
        let mut driver =
            TerminalDeliveryDriver::new_on(make_shared_data_for_tests, ReplaceBehaviour::Edited, 0);
        let db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
            "i7441b_tick",
            "O tick capture",
        )
        .await;
        let pool = db.connect_and_migrate().await;

        Arc::get_mut(&mut driver.shared).unwrap().pg_pool = Some(pool.clone());
        let bodies = if mode == 1 {
            vec![DRIVER_BODY, " tail"]
        } else {
            vec![DRIVER_BODY]
        };
        let f = Fixture::new(DRIVER_CHANNEL_ID, ProviderKind::Claude, &bodies).await;
        let (_http, _http_guard) = f.http().await;
        driver.inflight = f.row.clone();
        driver.inflight.user_msg_id = DRIVER_USER_MSG_ID;
        driver.inflight.current_msg_id = DRIVER_CURRENT_MSG_ID;
        driver.inflight.tmux_session_name = Some(DRIVER_TMUX_SESSION.into());
        driver.body = DRIVER_BODY.into();
        prove_claude_input(driver._temp.path(), &mut driver.inflight);
        {
            let channel = ChannelId::new(DRIVER_CHANNEL_ID);
            let old = driver.shared.tmux_watchers.get(&channel).unwrap();
            let handle = crate::services::discord::TmuxWatcherHandle {
                tmux_session_name: old.tmux_session_name.clone(),
                output_path: f.source.path.display().to_string(),
                paused: old.paused.clone(),
                resume_offset: old.resume_offset.clone(),
                cancel: old.cancel.clone(),
                pause_epoch: old.pause_epoch.clone(),
                turn_delivered: old.turn_delivered.clone(),
                last_heartbeat_ts_ms: old.last_heartbeat_ts_ms.clone(),
            };
            drop(old);
            driver.shared.tmux_watchers.insert(channel, handle);
        }

        inflight::save_inflight_state(&driver.inflight).unwrap();
        let _o = test_override::force_channels(&[(DRIVER_CHANNEL_ID, ClaudeTui)]);
        let (sent, _, row) = drive_bridge_stream_tick(&driver, driver.inflight.clone()).await;
        assert_eq!(sent, DRIVER_BODY.len(), "actual O tick consumes its prefix");
        let (mut ctx, mut state) = driver.parts();
        state.full_response = f.body.clone();
        state.response_sent_offset = sent;
        state.inflight_state = row;
        if mode == 2 {
            let (delegated, claim) = hand_off_after_done(&driver, &mut state).await;
            assert!(!delegated, "after-Done adoption retains bridge terminal");
            ctx.bridge_relay_delegated_to_watcher = delegated;
            ctx.bridge_output_owner = classify_bridge_output_owner(false, delegated);
            ctx.watcher_handoff_claim_outcome = claim;
        }
        let output = run(ctx, state).await;
        assert!(output.terminal_delivery_committed);
        let clear_row = output.inflight_state.clone();
        run_postlude(&driver, output, false, false).await;
        assert!(
            inflight::load_inflight_state(&ProviderKind::Claude, DRIVER_CHANNEL_ID).is_none(),
            "normal completion must clear its row: {:?}",
            clear_row.turn_nonce
        );
        assert_aged_delivery_settled(
            driver._temp.path(),
            &driver.shared,
            &ProviderKind::Claude,
            ChannelId::new(DRIVER_CHANNEL_ID),
            MessageId::new(DRIVER_USER_MSG_ID),
        )
        .await;
        assert!(f.get_calls.load(std::sync::atomic::Ordering::SeqCst) > 0);
        pool.close().await;
        db.drop().await;
    }
}
