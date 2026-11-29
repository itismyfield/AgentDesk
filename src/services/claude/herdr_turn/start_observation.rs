//! Reads the launch outcome and this execution's own SessionStart.
use super::{CancelToken, Duration, Handle, HookEvent, Instant, broadcast, session_handoff};
use crate::services::claude_tui::hook_server::HookEventKind;
use crate::services::herdr_launch::{HerdrLaunchError, HerdrLaunchOutcome};
use crate::services::provider::cancel_requested;
use tokio::sync::broadcast::error::RecvError;

const SESSION_START_WAIT: Duration = Duration::from_secs(30);

/// The nonce of a launch whose pane is recorded with its evidence; anything else stops the turn.
pub(crate) fn launched(
    outcome: Result<HerdrLaunchOutcome, HerdrLaunchError>,
) -> Result<String, String> {
    match outcome {
        Ok(HerdrLaunchOutcome::Launched {
            execution_nonce,
            evidence: Ok(()),
            ..
        }) => Ok(execution_nonce),
        other => Err(format!("herdr launch did not complete: {other:?}")),
    }
}

/// Waits for execution `nonce`'s SessionStart (a resume for its own `source=resume` start); a wait
/// that ran out, not one cancelled, is refused as this launch's own timeout.
pub(super) fn session_started(
    runtime: &Handle,
    hooks: &mut broadcast::Receiver<HookEvent>,
    (session_id, nonce, resume): (&str, &str, bool),
    cancel: Option<&CancelToken>,
) -> Result<(), String> {
    let deadline = Instant::now() + SESSION_START_WAIT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let missing = || format!("herdr turn: no SessionStart of {session_id}");
        if cancel_requested(cancel) {
            return Err(missing());
        }
        if left.is_zero() {
            let cause = crate::domain::retry_wait::RetryCause::OwnLaunchTimeout {
                nonce: nonce.to_owned(),
            };
            return Err(cause.refusal(&missing()));
        }
        let poll = left.min(Duration::from_millis(200));
        match runtime.block_on(tokio::time::timeout(poll, hooks.recv())) {
            Ok(Ok(event))
                if event.provider == "claude"
                    && event.kind == HookEventKind::SessionStart
                    && event.session_id == session_id
                    && (!resume || session_handoff::resumed_start(&event, session_id, nonce)) =>
            {
                return Ok(());
            }
            Ok(Err(RecvError::Closed)) => return Err("herdr turn: hook events closed".into()),
            _ => {}
        }
    }
}
