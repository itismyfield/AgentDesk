use tokio::runtime::Handle;

use super::{HerdrTurn, HerdrTurnPorts, launch, reprobe_pending_pane};
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
pub(super) fn probe_again(
    turn: &HerdrTurn<'_>,
    runtime: &Handle,
    ports: &dyn HerdrTurnPorts,
) -> Result<String, String> {
    let host = ports.launch_host().ok_or("herdr turn: no launch host")?;
    reprobe_pending_pane(
        runtime,
        turn.pool,
        launch(turn, None, false, ports.owner_port()),
        host,
    )
}
pub(super) fn refusal(
    turn: &HerdrTurn<'_>,
    record: &HostedExecution,
    session_id: &str,
    proven: Result<(), String>,
) -> String {
    let nonce = &record.execution_nonce;
    let pane = record.location.as_ref().map(|location| &location.pane_id);
    let terminate = crate::services::session_host::operation_policy::terminate_enabled();
    let context = crate::services::platform::active_provider_context("claude");
    let session_key = context.and_then(|context| context.session_key);
    let key = session_key.as_deref().unwrap_or("<its session key>");
    tracing::warn!(
        event = "herdr_turn_never_attached",
        channel = turn.channel_id,
        session_key = key,
        nonce = nonce.as_str(),
        pane = ?pane,
        evidence = ?proven,
        terminate,
    );
    let exit = match (proven, pane) {
        (Ok(()), _) if terminate => format!(
            "end it with `agentdesk herdr terminate --session-key {key} --execution-nonce {nonce} \
             --reason never-attached` (keeps the queue) or /clear (drops the queue)"
        ),
        (Ok(()), _) => {
            "ending it needs runtime.session_terminate_enabled, which is off: termination \
             is disabled here (herdr runbook: never-attached execution)"
                .to_string()
        }
        (Err(gap), Some(pane)) => format!(
            "its provider in pane {pane} is not proven ({gap}); once that pane is closed, \
             `agentdesk herdr retire {}` frees the channel",
            turn.channel_id
        ),
        (Err(_), None) => "no pane was recorded and its create outcome is unknown; it awaits \
             automatic resolution by a later turn or the restart pass"
            .to_string(),
    };
    format!(
        "herdr turn: pending execution {nonce} never attached (no logged start of {session_id}); \
         {exit}"
    )
}
