//! Regression coverage for terminal delivery epilogue routing.

use super::delivery_epilogue::*;
use super::delivery_epilogue_test_support::*;
use super::*;
#[cfg(unix)]
mod preparation_hold_tests;

use std::{
    future::Future,
    io::Write,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering},
    },
    task::{Context, Poll},
};

use crate::services::discord::{formatting::ReplaceLongMessageOutcome, gateway::GatewayFuture};
use tracing_subscriber::fmt::MakeWriter;

#[cfg(unix)]
mod codex_empty_tests;
mod o_done_reaction_tests;
mod provider_failure_tests;
#[cfg(all(test, unix))]
pub(crate) mod recovery_retry_guard_tests;
#[cfg(unix)]
pub(in crate::services::discord) mod rowless_receipt_tests;

mod turn_mode_anchor_tests;

#[tokio::test]
async fn scheduled_recovery_keeps_dispatch_unsettled_after_notice_delivery() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    for (recovery_retry, resume_failure) in [(true, false), (false, true)] {
        for (should_complete, should_fail) in [(true, false), (false, true)] {
            assert!(
                !settle_terminal_dispatch(TerminalDispatchSettlement {
                    shared: &shared,
                    dispatch_id: Some("profile-fallback-dispatch"),
                    adk_cwd: None,
                    full_response: "Recovery scheduled",
                    should_complete,
                    should_fail,
                    committed: true,
                    preserve: false,
                    resume_failure,
                    recovery_retry,
                })
                .await,
                "only the replacement turn may settle the original dispatch"
            );
        }
    }
}


#[derive(Clone)]
struct CapturingWriter(Arc<Mutex<Vec<u8>>>);

impl Write for CapturingWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .expect("capturing writer lock")
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for CapturingWriter {
    type Writer = CapturingWriter;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

struct NoopGateway;

impl TurnGateway for NoopGateway {
    fn send_message<'a>(
        &'a self,
        _channel_id: ChannelId,
        _content: &'a str,
    ) -> GatewayFuture<'a, Result<MessageId, String>> {
        panic!("delivery epilogue test must not send a message")
    }

    fn edit_message<'a>(
        &'a self,
        _channel_id: ChannelId,
        _message_id: MessageId,
        _content: &'a str,
    ) -> GatewayFuture<'a, Result<(), String>> {
        panic!("delivery epilogue test must not edit a message")
    }

    fn replace_message_with_outcome<'a>(
        &'a self,
        _channel_id: ChannelId,
        _message_id: MessageId,
        _content: &'a str,
    ) -> GatewayFuture<'a, Result<ReplaceLongMessageOutcome, String>> {
        panic!("delivery epilogue test must not replace a message")
    }

    fn schedule_retry_with_history<'a>(
        &'a self,
        _channel_id: ChannelId,
        _user_message_id: MessageId,
        _user_text: &'a str,
    ) -> GatewayFuture<'a, ()> {
        panic!("delivery epilogue test must not schedule a retry")
    }

    fn dispatch_queued_turn<'a>(
        &'a self,
        _channel_id: ChannelId,
        _intervention: &'a Intervention,
        _request_owner_name: &'a str,
        _has_more_queued_turns: bool,
        _dispatch_lease: Option<Arc<crate::services::turn_orchestrator::DispatchLease>>,
    ) -> GatewayFuture<'a, Result<(), String>> {
        panic!("delivery epilogue test must not dispatch a queued turn")
    }

    fn validate_live_routing<'a>(
        &'a self,
        _channel_id: ChannelId,
    ) -> GatewayFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn requester_mention(&self) -> Option<String> {
        None
    }

    fn can_chain_locally(&self) -> bool {
        false
    }

    fn bot_owner_provider(&self) -> Option<ProviderKind> {
        Some(ProviderKind::Claude)
    }
}

#[tokio::test]
async fn terminal_delivery_epilogue_routes_identity_mismatch_to_warn() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel_id = ChannelId::new(5_025);
    let current_msg_id = MessageId::new(5_026);
    let provider = ProviderKind::Claude;
    let mut stale = InflightTurnState::new(
        provider.clone(),
        channel_id.get(),
        Some("terminal-delivery-epilogue".to_string()),
        1,
        100,
        current_msg_id.get(),
        "stale turn".to_string(),
        None,
        None,
        None,
        None,
        0,
    );
    let newer = InflightTurnState::new(
        provider.clone(),
        channel_id.get(),
        Some("terminal-delivery-epilogue".to_string()),
        1,
        200,
        current_msg_id.get(),
        "newer turn".to_string(),
        None,
        None,
        None,
        None,
        0,
    );
    crate::services::discord::inflight::save_inflight_state(&newer).expect("seed newer owner");

    let shared = crate::services::discord::make_shared_data_for_tests();
    let gateway: Arc<dyn TurnGateway> = Arc::new(NoopGateway);
    let full_response = "delivered body".to_string();
    let delivery_response = full_response.clone();
    let adk_session_key = None;
    let adk_cwd = None;
    let dispatch_id = None;
    let turn_id = "terminal-delivery-epilogue-test".to_string();
    let mut response_sent_offset = 0;
    let mut terminal_full_replay_cleanup_msg_ids = Vec::new();
    let mut bridge_should_emit_completion = false;
    let mut status_panel_terminal_committed = false;
    let mut busy_requeue_outcome = None;

    let buffer = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .without_time()
        .with_writer(CapturingWriter(buffer.clone()))
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let _subscriber_guard = tracing::subscriber::set_default(subscriber);

    handle_delivery_epilogue(
        DeliveryEpilogueMessage::PostCommit,
        DeliveryEpilogueContext {
            shared_owned: &shared,
            gateway: &gateway,
            cancel_token: &Arc::new(crate::services::provider::CancelToken::new()),
            provider: &provider,
            channel_id,
            user_msg_id: None,
            current_msg_id,
            adk_session_key: &adk_session_key,
            adk_cwd: &adk_cwd,
            dispatch_id: &dispatch_id,
            turn_id: &turn_id,
            full_response: &full_response,
            delivery_response: &delivery_response,
            cancelled: false,
            transport_error: false,
            provider_failure: false,
            recovery_retry: false,
            resume_failure_detected: false,
            claude_tui_followup_pre_submit_requeue_candidate: false,
            claude_tui_busy_requeue_pending: false,
            busy_attempt_cost: std::time::Duration::ZERO,
            tui_error_classification: TuiErrorClassification::default(),
            #[cfg(unix)]
            bridge_tui_gate_outcome_early: Some(
                crate::services::discord::tmux::TuiCompletionGateOutcome::NotGated,
            ),
            terminal_delivery_committed: true,
            already_receipted: false,
            terminal_body_visible: true,
            preserve_inflight_for_cleanup_retry: false,
            should_complete_work_dispatch_after_delivery: false,
            should_fail_dispatch_after_delivery: false,
            bridge_relay_delegated_to_watcher: false,
            watcher_delivery_pin: None,
            inflight_generation: 0,
            transcript_terminal_error: false,
        },
        DeliveryEpilogueState {
            input_marked: &mut false,
            response_sent_offset: &mut response_sent_offset,
            inflight_state: &mut stale,
            terminal_full_replay_cleanup_msg_ids: &mut terminal_full_replay_cleanup_msg_ids,
            bridge_should_emit_completion: &mut bridge_should_emit_completion,
            status_panel_terminal_committed: &mut status_panel_terminal_committed,
            busy_requeue_outcome: &mut busy_requeue_outcome,
        },
    )
    .await;

    let logs = String::from_utf8(buffer.lock().expect("captured logs lock").clone())
        .expect("captured logs must be UTF-8");
    assert_eq!(response_sent_offset, full_response.len());
    assert!(
        logs.contains(
            "turn bridge delivered the terminal answer but could not mirror terminal_delivery_committed"
        ),
        "the production epilogue must route an identity-mismatch outcome to WARN; logs={logs}"
    );
}

/// Hard bound on the manual-poll sweep. Expiry is a FAILURE, never a quiet
/// green: a driver that stops making progress must look like a broken witness.
const DRIVER_POLL_BUDGET: usize = 4_096;
/// Polls `future` at most `polls` times and reports whether it completed. The
/// budget is a hard bound: running out is reported to the caller as "did not
/// complete", and every caller turns that into a FAILURE rather than a pass.
fn poll_at_most<F: Future>(future: &mut Pin<Box<F>>, polls: usize) -> bool {
    let mut cx = Context::from_waker(std::task::Waker::noop());
    for _ in 0..polls {
        if future.as_mut().poll(&mut cx).is_ready() {
            return true;
        }
    }
    false
}

/// #5191 S1-prep baseline. The bridge enters its terminal publish with
/// `watcher.turn_delivered` STILL FALSE, and only the epilogue's post-commit
/// store turns it true afterwards.
///
/// This is the exact ordering the duplicate-relay symptom rides on: between the
/// publish landing on Discord and the epilogue store, a resuming watcher reads
/// `false` and relays the same answer again. S1-fix moves a CAS claim ahead of
/// the fork, at which point `marker_at_entry` below becomes `true` — an
/// intentional edit to this assertion, not a silent behaviour change.
#[tokio::test]
async fn driver_terminal_publish_currently_starts_with_the_watcher_marker_unset_5191() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 1);
    assert!(
        !driver.marker(),
        "the driver starts from an unclaimed marker"
    );

    let (ctx, state) = driver.parts();
    let output = tokio::time::timeout(DRIVER_TIMEOUT, run_terminal_outcome_delivery(ctx, state))
        .await
        .expect("terminal outcome delivery must not hang");

    let publishes = driver.publish_entries();
    assert_eq!(
        publishes.len(),
        1,
        "the driver must reach the inline terminal replace exactly once; observed={:?}",
        driver.observations()
    );
    assert!(
        !publishes[0].marker_at_entry,
        "BASELINE: today the bridge publishes with turn_delivered still false"
    );
    assert!(
        driver.marker(),
        "the epilogue's post-commit store is what leaves the marker true today"
    );
    assert!(
        output.terminal_delivery_committed,
        "an EditedOriginal replace commits the terminal delivery"
    );
    assert!(
        !output.preserve_inflight_for_cleanup_retry,
        "a committed delivery does not preserve inflight for retry"
    );
}

/// #5191 S1-prep baseline. A replace that is NOT committed preserves the turn
/// for retry, and `bridge_epilogue_marks_watcher_delivered` therefore refuses to
/// mark the watcher — the marker stays false end to end.
///
/// S1-fix must keep this false: a claim taken before the fork has to be ROLLED
/// BACK here. If it ever reports true, the watcher is permanently suppressed for
/// a turn that was never delivered, which is the slice's absolute-line failure.
#[tokio::test]
async fn driver_uncommitted_terminal_replace_leaves_the_watcher_unmarked_5191() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Failed, 1);

    let (ctx, state) = driver.parts();
    let output = tokio::time::timeout(DRIVER_TIMEOUT, run_terminal_outcome_delivery(ctx, state))
        .await
        .expect("terminal outcome delivery must not hang");

    assert_eq!(driver.publish_entries().len(), 1);
    assert!(
        output.preserve_inflight_for_cleanup_retry,
        "a failed replace preserves the turn for retry"
    );
    assert!(
        !output.terminal_delivery_committed,
        "a failed replace does not commit the terminal delivery"
    );
    assert!(
        !driver.marker(),
        "an undelivered turn must never suppress the watcher"
    );
}

/// #5191 S1-prep: the driver can drive an UNWIND out of the production publish
/// and observe the marker afterwards. That capability is the whole reason this
/// harness exists ahead of S1-fix — the P0 witness (a claim leaking through a
/// panic and permanently suppressing the watcher) is unreachable without it.
///
/// The baseline value is `false` because nothing claims the marker yet. After
/// S1-fix the claim sets it true before the publish and the guard's `Drop` must
/// restore it to false along this same unwind; the assertion text stays, the
/// mechanism under it changes.
#[tokio::test]
async fn driver_publish_panic_unwinds_and_leaves_the_watcher_unmarked_5191() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let driver = TerminalDeliveryDriver::new(ReplaceBehaviour::PanicMidPublish, 1);
    let (ctx, state) = driver.parts();
    let mut future = Box::pin(run_terminal_outcome_delivery(ctx, state));

    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        poll_at_most(&mut future, DRIVER_POLL_BUDGET)
    }));

    let payload = unwound.expect_err("the production publish must unwind the driven future");
    let message = payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or_default()
        .to_string();
    assert!(
        message.contains(DRIVER_PUBLISH_PANIC),
        "the unwind must come from inside the publish, not from the harness; payload={message}"
    );
    assert_eq!(
        driver.publish_entries().len(),
        1,
        "the unwind must happen at the publish seam"
    );
    assert_eq!(
        driver.completed_publications(),
        0,
        "the panicking publish never resolved, so nothing landed"
    );
    assert!(
        !driver.marker(),
        "an unwound turn must never leave the watcher suppressed"
    );
    drop(future);
}

/// #5191 S1-prep: the manual-poll DROP SWEEP, and the marker table it measures.
///
/// Every gateway call the driver serves suspends once, so dropping the driven
/// future after `n` polls lands at real interior points of the production call
/// graph. Today the table is uniform: no reachable drop point leaves the marker
/// set, because only the epilogue's post-commit store sets it and nothing
/// suspends after that store.
///
/// S1-fix inverts the interesting half — once a publish has RESOLVED
/// successfully, a drop must leave the marker `true` — and that inversion is
/// what kills a mutant that moves `settle` behind the epilogue.
///
/// ENTRY IS NOT SUCCESS. The fake gateway records an entry observation when the
/// production code reaches the method, then suspends, and only resolves the
/// outcome on a later poll. So a drop at the poll that entered the publish is
/// NOT a post-success drop: nothing was delivered there, and rolling the marker
/// back at that point is correct rather than a defect. The invariant and the
/// counting below are therefore built on `completed_publications`, never on the
/// entry observations. Measured for this fixture (one suspension per gateway
/// call): the publish resolves on poll 2, and the single post-success
/// non-completing drop point is poll 2 — the epilogue's stale-prefix drain.
///
/// The sweep drives a recovery turn with no anchored user message; the
/// `.await`-driven tests above cover the anchored-user-message shape.
#[tokio::test]
async fn driver_drop_sweep_measures_the_current_marker_at_every_suspension_5191() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    // (polls, completed, publications_landed, marker)
    let mut table: Vec<(usize, bool, usize, bool)> = Vec::new();
    let mut polls_to_complete = None;
    for polls in 0..DRIVER_POLL_BUDGET {
        let driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 1);
        let (mut ctx, state) = driver.parts();
        ctx.user_msg_id = None;
        let mut future = Box::pin(run_terminal_outcome_delivery(ctx, state));
        let completed = poll_at_most(&mut future, polls);
        drop(future);
        table.push((
            polls,
            completed,
            driver.completed_publications(),
            driver.marker(),
        ));
        if completed {
            polls_to_complete = Some(polls);
            break;
        }
    }
    let polls_to_complete =
        polls_to_complete.expect("the driven future must complete inside the sweep's poll budget");

    for (polls, completed, landed, marker) in &table {
        if *completed {
            assert!(
                *marker,
                "a completed committed delivery must leave the watcher marked (polls={polls})"
            );
        } else {
            assert!(
                !*marker,
                "BASELINE: dropping at poll {polls} leaves the watcher unmarked \
                 (publications_landed={landed})"
            );
        }
    }

    // The sweep is only a witness for a late settle if it can drop AFTER a
    // publish actually landed. Measured value for this fixture: exactly one
    // such point. S1-fix inverts the marker expectation there.
    let post_success_drop_points = table
        .iter()
        .filter(|(_, completed, landed, _)| !*completed && *landed > 0)
        .count();
    assert_eq!(
        post_success_drop_points, 1,
        "measured shape: exactly one drop point sits after a publish resolved and \
         before the future completes; table={table:?}"
    );
    assert!(
        polls_to_complete >= 3,
        "the sweep needs interior suspension points to be a witness at all, \
         but the future completed in {polls_to_complete} polls"
    );
}

/// #5191 S1-prep (U8 pre-measurement): the legacy long-chunk arm is reachable
/// from this driver. A body that needs several Discord messages, with no
/// ordered tmux range, routes past both cut-over decisions into
/// `apply_bridge_long_chunks_legacy`, which sends new chunks and deletes the
/// placeholder instead of replacing in place.
///
/// That matters because the ordering witnesses have to cover more than one
/// publishing arm: a claim placed correctly for the inline replace says nothing
/// about this one. The baseline is the same — this arm also publishes with the
/// watcher marker still unset.
#[tokio::test]
async fn driver_reaches_the_legacy_long_chunk_arm_with_an_unordered_range_5191() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let driver =
        TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 1).with_body("chunk ".repeat(1_200));
    let (ctx, state) = driver.parts();
    let output = tokio::time::timeout(DRIVER_TIMEOUT, run_terminal_outcome_delivery(ctx, state))
        .await
        .expect("terminal outcome delivery must not hang");

    let observed = driver.observations();
    assert!(
        observed.iter().any(|call| call.call == DriverCall::Send),
        "the long-chunk arm sends new chunks; observed={observed:?}"
    );
    assert!(
        driver.publish_entries().is_empty(),
        "the long-chunk arm must not take the inline replace; observed={observed:?}"
    );
    assert!(
        observed.iter().all(|call| !call.marker_at_entry),
        "BASELINE: the long-chunk arm also publishes with turn_delivered unset"
    );
    assert!(
        output.terminal_delivery_committed,
        "a successful long-chunk send commits the terminal delivery"
    );
}

#[tokio::test]
async fn resume_pin_delivery_epilogue_stamps_only_current_incarnation() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    for case in ["same", "stale", "missing", "cancelled"] {
        let driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 1);
        let (mut ctx, state) = driver.parts();
        let owner = ctx.watcher_owner_channel_id;
        let mut replacement_marker = None;
        if case == "stale" {
            let old = driver.shared.tmux_watchers.get(&owner).unwrap();
            let marker = Arc::new(AtomicBool::new(false));
            let replacement = TmuxWatcherHandle {
                tmux_session_name: old.tmux_session_name.clone(),
                output_path: old.output_path.clone(),
                paused: Arc::new(AtomicBool::new(false)),
                resume_offset: Arc::new(Mutex::new(None)),
                cancel: Arc::new(AtomicBool::new(false)),
                pause_epoch: Arc::new(AtomicU64::new(0)),
                turn_delivered: marker.clone(),
                last_heartbeat_ts_ms: Arc::new(AtomicI64::new(0)),
            };
            drop(old);
            driver.shared.tmux_watchers.insert(owner, replacement);
            replacement_marker = Some(marker);
        } else if case == "missing" {
            ctx.watcher_delivery_pin = None;
        } else if case == "cancelled" {
            driver
                .shared
                .tmux_watchers
                .get(&owner)
                .unwrap()
                .cancel
                .store(true, Ordering::Release);
        }
        let output =
            tokio::time::timeout(DRIVER_TIMEOUT, run_terminal_outcome_delivery(ctx, state))
                .await
                .expect("delivery epilogue must complete");
        assert!(
            output.terminal_delivery_committed,
            "{case}: delivery must commit"
        );
        assert_eq!(
            driver.publish_entries().len(),
            1,
            "{case}: real publish required"
        );
        if let Some(marker) = replacement_marker {
            assert!(
                !marker.load(Ordering::Acquire),
                "stale epilogue must not stamp replacement B"
            );
        }
        assert_eq!(driver.marker(), case == "same", "{case}: captured A marker");
    }
}

mod rest_delivery_tests;


/// A delegated TUI body is O's through tick and terminal on any gateway. Without a direct gateway
/// the channel is alarmed only while this process's writer is not taking it; Legacy raises none.
#[tokio::test]
async fn o_delegated_tui_body_is_cut_on_every_gateway_and_alarmed_only_without_a_writer() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::tui_o::cutover::{intake_route::test_probe, test_override};
    // Alarms are process-wide, so the cases run in this order in a process of their own.
    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::o_delegated_tui_body_is_cut_on_every_gateway_and_alarmed_only_without_a_writer"
    )) {
        return;
    }
    let halted = format!("tui_o:halted:{DRIVER_CHANNEL_ID}");
    let raised = || crate::services::tui_o::alarm::health_reasons().contains(&halted);
    // (selected, direct, writer taking the channel)
    for (selected, direct, taking) in [
        (false, false, false),
        (true, true, false),
        (true, false, true),
        (true, false, false),
    ] {
        let case = format!("selected={selected} direct={direct} taking={taking}");
        let mut driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 0);
        driver.gateway = Arc::new(DriverGateway {
            #[cfg(unix)]
            published_census: driver.published_census.clone(),
            chain_locally: true,
            direct,
            marker: driver.marker.clone(),
            observations: driver.observations.clone(),
            completed_publications: driver.completed_publications.clone(),
            published_bodies: driver.published_bodies.clone(),
            replace: ReplaceBehaviour::Edited,
            yields_per_call: 0,
            check: driver.body_check.clone(),
        });
        driver.inflight.runtime_kind = Some(ClaudeTui);
        crate::services::discord::inflight::save_inflight_state(&driver.inflight)
            .expect("seed the TUI-kind row");
        let channel = DRIVER_CHANNEL_ID + u64::from(!selected);
        let _forced = test_override::force_channels(&[(channel, ClaudeTui)]);
        let _writer = test_probe::answer_with(move |_| taking);

        let (offset, full_response, inflight) =
            drive_bridge_stream_tick(&driver, driver.inflight.clone()).await;
        if !selected {
            assert!(!raised(), "{case}: a Legacy channel raises no O alarm");
            continue;
        }
        // The last chunk lands after the final tick, so the terminal sees an unsent tail.
        const TAIL: &str = "\nADK tail streamed after the last tick";
        let (ctx, mut state) = driver.parts();
        (
            state.response_sent_offset,
            state.full_response,
            state.inflight_state,
        ) = (offset, format!("{full_response}{TAIL}"), inflight);
        let output =
            tokio::time::timeout(DRIVER_TIMEOUT, run_terminal_outcome_delivery(ctx, state))
                .await
                .expect("terminal outcome delivery must not hang");

        let observed = driver.observations();
        let body_writes = observed
            .iter()
            .filter(|o| {
                matches!(
                    o.call,
                    DriverCall::Replace | DriverCall::Send | DriverCall::Edit
                )
            })
            .count();
        assert_eq!(
            body_writes, 0,
            "{case}: no gateway body write; observed={observed:?}"
        );
        assert_eq!(
            offset,
            DRIVER_BODY.len(),
            "{case}: the tick consumes O's body"
        );
        assert!(
            output.terminal_delivery_committed && !output.preserve_inflight_for_cleanup_retry,
            "{case}: the consumed turn commits without transport or a retry"
        );
        assert_eq!(
            raised(),
            !direct && !taking,
            "{case}: only a body waiting for a writer that is not taking it is alarmed"
        );
    }
}

// Cancellation uses the destination membership and holds uncertain selected identities without consuming them.
#[tokio::test]
async fn o_channel_cancel_uses_destination_and_holds_unknown_kind() {
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};

    let buffer = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .without_time()
        .with_writer(CapturingWriter(buffer.clone()))
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let a = DRIVER_CHANNEL_ID;
    let b = DRIVER_CHANNEL_ID + 100;
    let cases = [
        (
            "selected_destination",
            a,
            b,
            true,
            Some(ClaudeTui),
            0,
            false,
        ),
        ("selected_owner_only", b, a, true, Some(ClaudeTui), 1, false),
        ("empty_membership", a, b, false, Some(ClaudeTui), 1, false),
        ("selected_unknown_kind", a, b, true, None, 0, true),
        ("outside_unknown_kind", b, a, true, None, 1, false),
        ("selected_changed_kind", a, b, true, Some(CodexTui), 0, true),
    ];
    for (name, destination, owner, selected, kind, writes, held) in cases {
        buffer.lock().unwrap().clear();
        let body = format!("writer cancellation body for {name}");
        let driver =
            TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 0).with_body(body.clone());
        let (mut ctx, mut state) = driver.parts();
        ctx.cancelled = true;
        ctx.channel_id = ChannelId::new(destination);
        ctx.watcher_owner_channel_id = ChannelId::new(owner);
        ctx.watcher_delivery_pin = None;
        ctx.user_msg_id = None;
        state.inflight_state.channel_id = destination;
        state.inflight_state.runtime_kind = kind;
        state.terminal_full_replay_cleanup_msg_ids.clear();
        crate::services::discord::inflight::save_inflight_state(&state.inflight_state)
            .expect("seed matching destination row");
        let channels = if selected {
            vec![(a, ClaudeTui)]
        } else {
            Vec::new()
        };
        let _o = crate::services::tui_o::cutover::test_override::force_channels(&channels);

        let output =
            tokio::time::timeout(DRIVER_TIMEOUT, run_terminal_outcome_delivery(ctx, state))
                .await
                .expect("cancel delivery must finish");
        let logs = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
        assert_eq!(
            logs.contains("tui_o output identity held"),
            held,
            "{name}: {logs}"
        );
        let observed = driver.observations();
        let body_calls = observed
            .iter()
            .filter(|observation| {
                matches!(
                    observation.call,
                    DriverCall::Replace | DriverCall::Send | DriverCall::Edit
                )
            })
            .count();
        assert_eq!(body_calls, writes, "{name}: {observed:?}");
        assert_eq!(driver.completed_publications(), writes, "{name}");
        let published = driver.published_bodies.lock().unwrap();
        assert_eq!(published.len(), writes, "{name}: {published:?}");
        if writes == 1 {
            assert_eq!(published[0], body, "{name}: cancelled body has no footer");
        }
        if held {
            assert!(
                output.preserve_inflight_for_cleanup_retry,
                "{name}: hold preserves retry"
            );
            assert!(
                !output.status_panel_terminal_committed,
                "{name}: hold is not successful consumption"
            );
            assert!(
                !output.terminal_delivery_committed,
                "{name}: hold is not delivery evidence"
            );
            assert_eq!(
                output.response_sent_offset, 0,
                "{name}: hold retains body offset"
            );
            assert_eq!(output.full_response, body, "{name}: hold retains body");
            assert!(
                !observed
                    .iter()
                    .any(|observation| observation.call == DriverCall::Delete),
                "{name}: hold retains the existing placeholder"
            );
        }
    }
}

/// A /stop on a listed channel's TUI turn drops only the Legacy placeholder: the cancelled
/// partial body is O's, so no replace carries it, while an unlisted channel still shows it.
#[tokio::test]
async fn o_delegated_cancelled_partial_body_is_not_replaced() {
    for delegated in [false, true] {
        let mut driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 0);
        driver.inflight.runtime_kind =
            Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
        crate::services::discord::inflight::save_inflight_state(&driver.inflight)
            .expect("seed the TUI-kind row");
        let listed = if delegated {
            vec![(
                driver.inflight.channel_id,
                crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
            )]
        } else {
            Vec::new()
        };
        let _o = crate::services::tui_o::cutover::test_override::force_channels(&listed);
        let (mut ctx, state) = driver.parts();
        ctx.cancelled = true;
        let output =
            tokio::time::timeout(DRIVER_TIMEOUT, run_terminal_outcome_delivery(ctx, state))
                .await
                .expect("terminal outcome delivery must not hang");
        let observed = driver.observations();
        let shown = driver.published_bodies.lock().unwrap().clone();
        let body_shown = shown.iter().any(|body| body.contains(DRIVER_BODY));
        assert_eq!(body_shown, !delegated, "delegated={delegated}: {shown:?}");
        if delegated {
            let writes = observed.iter().filter(|o| {
                matches!(
                    o.call,
                    DriverCall::Replace | DriverCall::Send | DriverCall::Edit
                )
            });
            assert_eq!(writes.count(), 0, "observed={observed:?}");
            assert!(
                observed.iter().any(|o| o.call == DriverCall::Delete),
                "the Legacy placeholder is dropped; observed={observed:?}"
            );
            assert!(!output.preserve_inflight_for_cleanup_retry);
        }
    }
}

/// A /stop whose turn runs on a host that is not legacy tmux leaves the turn's inflight row for
/// its owner through the completion postlude; a legacy or process turn's row is cleared there.
#[cfg(unix)]
#[tokio::test]
async fn a_stopped_turn_on_another_host_keeps_its_inflight_row() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    for host in ["process", "legacy", "herdr"] {
        let mut driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 0);
        // The legacy stop's tmux reads go to a private socket directory with no server.
        let sockets = tempfile::TempDir::new().unwrap();
        let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
        let _tmux = (
            set("TMUX_TMPDIR", sockets.path()),
            crate::config::TestEnvVarGuard::capture_after_shared_test_env_lock("TMUX"),
        );
        unsafe { std::env::remove_var("TMUX") };
        driver.inflight.runtime_kind = Some(ClaudeTui);
        crate::services::discord::inflight::save_inflight_state(&driver.inflight)
            .expect("seed the TUI-kind row");
        let listed = vec![(driver.inflight.channel_id, ClaudeTui)];
        let _o = crate::services::tui_o::cutover::test_override::force_channels(&listed);
        let (mut ctx, state) = driver.parts();
        ctx.cancelled = true;
        let name = format!("p6asb-epilogue-{host}");
        let marker = crate::services::tmux_common::session_temp_path(&name, "host_kind");
        std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
        let _ = std::fs::remove_file(&marker);
        if host == "herdr" {
            std::fs::write(&marker, "herdr").unwrap();
        }
        if host != "process" {
            state.cancel_token.bind_claude_tmux_session(&name);
        }
        let output =
            tokio::time::timeout(DRIVER_TIMEOUT, run_terminal_outcome_delivery(ctx, state))
                .await
                .expect("terminal outcome delivery must not hang");
        rowless_receipt_tests::run_postlude(&driver, output, false, true).await;
        let _ = std::fs::remove_file(&marker);
        let provider = driver.inflight.provider_kind().expect("the row's provider");
        let load = crate::services::discord::inflight::load_inflight_state_read_only;
        let row = load(&provider, driver.inflight.channel_id);
        assert_eq!(row.is_some(), host == "herdr", "{host}");
    }
}

/// A terminal or /stop with no answer to publish (empty, whitespace or TUI chrome only) leaves a
/// pending adoption; one that publishes the body ends it first, and Legacy shows that body once.
#[tokio::test]
async fn only_a_terminal_or_stop_with_text_ends_a_pending_adoption() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::tui_o::channel_policy::{Adoption, BodyCheck};
    use crate::services::tui_o::cutover::test_override;
    for (cancelled, body) in [
        (false, ""),
        (false, " \n"),
        (false, "No response requested."),
        (true, ""),
        (true, " \n"),
        (false, DRIVER_BODY),
        (true, DRIVER_BODY),
    ] {
        let mut driver =
            TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 0).with_body(body.to_string());
        driver.inflight.runtime_kind = Some(ClaudeTui);
        crate::services::discord::inflight::save_inflight_state(&driver.inflight)
            .expect("seed the TUI-kind row");
        let _candidates = test_override::force_candidates(&[(DRIVER_CHANNEL_ID, ClaudeTui)]);
        let check = BodyCheck::watch(DRIVER_CHANNEL_ID, DRIVER_BODY);
        driver.body_check.set(check.clone()).unwrap();
        let (mut ctx, state) = driver.parts();
        ctx.cancelled = cancelled;
        tokio::time::timeout(DRIVER_TIMEOUT, run_terminal_outcome_delivery(ctx, state))
            .await
            .expect("terminal outcome delivery must not hang");
        let shown = driver.published_bodies.lock().unwrap().clone();
        let with_body = body == DRIVER_BODY;
        let case = format!("cancelled={cancelled} body={body:?}: {shown:?}");
        check.assert_settled();
        let expected = if with_body {
            Adoption::Released
        } else {
            Adoption::Pending
        };
        assert_eq!(check.adoption(), expected, "{case}");
        let bodies = shown
            .iter()
            .filter(|shown| shown.contains(DRIVER_BODY))
            .count();
        assert_eq!(bodies, usize::from(with_body), "{case}");
    }
}

/// A terminal whose delivery lease another holder keeps sends no body, so a pending adoption
/// stays pending.
#[tokio::test]
async fn a_terminal_that_loses_its_delivery_lease_leaves_a_pending_adoption() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::tui_o::channel_policy::{Adoption, BodyCheck};
    let mut driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 0);
    driver.inflight.runtime_kind = Some(ClaudeTui);
    driver.inflight.turn_start_offset = Some(0);
    crate::services::discord::inflight::save_inflight_state(&driver.inflight)
        .expect("seed the TUI-kind row");
    let _candidates = crate::services::tui_o::cutover::test_override::force_candidates(&[(
        DRIVER_CHANNEL_ID,
        ClaudeTui,
    )]);
    let check = BodyCheck::watch(DRIVER_CHANNEL_ID, DRIVER_BODY);
    driver.body_check.set(check.clone()).unwrap();
    let channel = ChannelId::new(DRIVER_CHANNEL_ID);
    let generation = driver.shared.restart.current_generation;
    let key = bridge_delivery_lease_key_for_inflight(channel, generation, &driver.inflight);
    let holder = crate::services::discord::LeaseHolder::Watcher { instance_id: 7 };
    let deadline = crate::services::discord::lease_now_ms() + 60_000;
    let cell = driver.shared.delivery_lease(channel);
    assert!(
        cell.try_acquire(key, holder, 0, 64, deadline),
        "another holder takes the lease"
    );
    let (mut ctx, state) = driver.parts();
    ctx.tmux_last_offset = Some(64);
    tokio::time::timeout(DRIVER_TIMEOUT, run_terminal_outcome_delivery(ctx, state))
        .await
        .expect("terminal outcome delivery must not hang");
    let shown = driver.published_bodies.lock().unwrap().clone();
    assert!(
        !shown.iter().any(|body| body.contains(DRIVER_BODY)),
        "{shown:?}"
    );
    check.assert_settled();
    assert_eq!(check.adoption(), Adoption::Pending);
}

/// A turn the watcher owns retires the placeholder at its end only on O's channel, where the
/// placeholder is the live panel and never holds a body; a Legacy channel keeps main's choice.
#[tokio::test]
async fn a_watcher_owned_turn_end_deletes_the_o_panel_only_on_o_channels() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::tui_o::cutover::test_override;
    for o_owned in [false, true] {
        let mut driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 0);
        driver.inflight.runtime_kind = Some(ClaudeTui);
        crate::services::discord::inflight::save_inflight_state(&driver.inflight)
            .expect("seed the TUI-kind row");
        let owned = [(DRIVER_CHANNEL_ID, ClaudeTui)];
        let _boot = test_override::force_channels(if o_owned { &owned } else { &[] });
        let (mut ctx, state) = driver.parts();
        ctx.bridge_output_owner = Some(BridgeOutputOwner::WatcherRelay);
        tokio::time::timeout(DRIVER_TIMEOUT, run_terminal_outcome_delivery(ctx, state))
            .await
            .expect("terminal outcome delivery must not hang");
        let calls: Vec<_> = driver.observations().into_iter().map(|o| o.call).collect();
        let deletes = calls
            .iter()
            .filter(|call| **call == DriverCall::Delete)
            .count();
        assert_eq!(
            deletes,
            usize::from(o_owned),
            "o_owned={o_owned}: {calls:?}"
        );
        assert!(
            !calls.contains(&DriverCall::Send),
            "o_owned={o_owned}: {calls:?}"
        );
    }
}

#[tokio::test]
async fn a2_claude_completion_requires_this_attempts_exact_user_receipt() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 1);
    let (mut ctx, mut state) = driver.parts();
    state.inflight_state.runtime_kind =
        Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
    #[cfg(unix)]
    {
        ctx.bridge_tui_gate_outcome_early =
            Some(crate::services::discord::tmux::TuiCompletionGateOutcome::NotGated);
    }
    let output = run_terminal_outcome_delivery(ctx, state).await;
    assert!(
        !output.bridge_should_emit_completion,
        "an answer-like body is not a submission receipt"
    );
    assert!(
        !output.status_panel_terminal_committed,
        "no completion footer or Response sent without exact input proof"
    );
}

#[test]
#[cfg(unix)]
fn bundle_external_completion_requires_the_admitted_native_user_range() {
    use crate::services::tui_prompt_dedupe::{self, TuiRuntimeBinding};
    use std::os::unix::fs::MetadataExt;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let session = format!("bundle-native-{}", uuid::Uuid::new_v4());
    let path = dir.path().join("native.jsonl");
    std::fs::write(
        crate::services::tmux_common::session_temp_path(&session, "generation"),
        "1",
    )
    .unwrap();
    let record = format!(
        "{}\n",
        serde_json::json!({"type":"user", "sessionId":"native-sid", "message":{"content":"native prompt"}})
    );
    std::fs::write(&path, &record).unwrap();
    let metadata = std::fs::metadata(&path).unwrap();
    tui_prompt_dedupe::register_tmux_runtime_binding(
        &session,
        TuiRuntimeBinding {
            runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
            output_path: path.display().to_string(),
            session_id: Some("native-sid".into()),
            relay_output_path: None,
            input_fifo_path: None,
            last_offset: 0,
            relay_last_offset: None,
        },
    );
    let mut state = InflightTurnState::new(
        ProviderKind::Claude,
        7_314_555,
        None,
        7,
        8,
        9,
        "native prompt".into(),
        Some("native-sid".into()),
        Some(session.clone()),
        Some(path.display().to_string()),
        None,
        0,
    );
    state.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
    state.turn_source = inflight::TurnSource::ExternalInput;
    state.last_offset = record.len() as u64;
    state.tui_terminal_source_file_identity = Some((metadata.dev(), metadata.ino()));
    state.tui_terminal_generation_mtime_ns = Some(
        crate::services::discord::outbound::delivery_record::current_generation_mtime_ns(&session),
    );
    let confirmed = |row: &InflightTurnState| {
        super::completion_proof::input_confirmed(&ProviderKind::Claude, row, "answer")
    };
    assert!(
        confirmed(&state),
        "one exact native user record proves the admitted external turn"
    );
    let mut unknown_sid = state.clone();
    unknown_sid.session_id = None;
    assert!(
        confirmed(&unknown_sid),
        "only the pinned native user record recovers a missing reader SID"
    );
    for defect in [
        "sid",
        "text",
        "range",
        "inode",
        "generation",
        "managed",
        "missing",
        "duplicate",
    ] {
        let mut changed = state.clone();
        std::fs::write(&path, &record).unwrap();
        match defect {
            "sid" => changed.session_id = Some("stale-sid".into()),
            "text" => changed.user_text = "different prompt".into(),
            "range" => changed.turn_start_offset = Some(record.len() as u64),
            "inode" => changed.tui_terminal_source_file_identity = Some((0, 0)),
            "generation" => changed.tui_terminal_generation_mtime_ns = Some(0),
            "managed" => changed.turn_source = inflight::TurnSource::Managed,
            "missing" => {
                std::fs::write(&path, "").unwrap();
            }
            "duplicate" => {
                std::fs::write(&path, format!("{record}{record}")).unwrap();
                changed.last_offset *= 2;
            }
            _ => unreachable!(),
        }
        assert!(!confirmed(&changed), "native proof refuses {defect}");
    }
}

/// The delivery commit stores the scheduled outcome from the same transcript
/// facts the postlude classifies, so a restart settles the turn the same way.
#[tokio::test]
async fn the_delivery_commit_stores_the_scheduled_outcome_of_its_transcript() {
    use crate::services::discord::scheduled_turn::ScheduledTurnMark;
    use crate::services::scheduled_messages::turn_completion::ScheduledTurnOutcome as Outcome;
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    for (terminal_error, cancelled, expected) in [
        (false, false, Some(Outcome::Delivered)),
        (true, false, Some(Outcome::ProviderError)),
        (false, true, None),
    ] {
        let mut driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 1);
        driver.inflight.scheduled = ScheduledTurnMark::Scheduled {
            turn_id: "terminal-delivery-driver-5191".to_string(),
            isolated: true,
            outcome: None,
        };
        crate::services::discord::inflight::save_inflight_state(&driver.inflight).unwrap();
        driver.inflight = crate::services::discord::inflight::load_inflight_state(
            &ProviderKind::Claude,
            DRIVER_CHANNEL_ID,
        )
        .expect("marked driver row");
        let (mut ctx, state) = driver.parts();
        ctx.transcript_terminal_error = terminal_error;
        ctx.cancelled = cancelled;
        let output =
            tokio::time::timeout(DRIVER_TIMEOUT, run_terminal_outcome_delivery(ctx, state))
                .await
                .expect("terminal outcome delivery must not hang");
        let case = format!("terminal_error={terminal_error} cancelled={cancelled}");
        if !cancelled {
            assert!(output.terminal_delivery_committed, "{case}");
        }
        let stored = crate::services::discord::inflight::load_inflight_state(
            &ProviderKind::Claude,
            DRIVER_CHANNEL_ID,
        )
        .and_then(|row| row.scheduled.outcome());
        assert_eq!(stored, expected, "{case}");
    }
}

mod routine_presentation_tests;
