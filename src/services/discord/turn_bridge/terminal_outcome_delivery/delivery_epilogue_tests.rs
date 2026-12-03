//! Regression coverage for terminal delivery epilogue routing.

use super::delivery_epilogue::*;
use super::delivery_epilogue_test_support::*;
use super::*;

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

mod rest_delivery_tests;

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

mod routine_presentation_tests;
