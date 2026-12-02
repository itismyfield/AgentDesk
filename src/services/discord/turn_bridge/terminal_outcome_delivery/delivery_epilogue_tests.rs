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
    task::Context,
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

mod routine_presentation_tests;
