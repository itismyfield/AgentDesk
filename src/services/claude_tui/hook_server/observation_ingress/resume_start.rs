use super::{
    IngressOutcome::{self, NotDurable, Unavailable},
    NotDurableReason, UnavailableReason, current_context, discovery_done,
};
use crate::services::session_host::{self, with_tmux_source_authority};
use crate::services::tui_prompt_dedupe::binding_context::{CapturedContext, HookBindingEnvelope};
use crate::services::tui_prompt_dedupe::binding_events::{
    CauseSource, Committed, HookSignal, Proposal, hosted_launch, record_source, start_log_read,
};
use crate::services::tui_prompt_dedupe::hosted_execution_listed;

pub(super) fn record(
    payload_session: &str,
    hook: &HookSignal,
    envelope: Option<&HookBindingEnvelope>,
) -> Result<(), IngressOutcome> {
    let mode = match (hook.event.as_str(), hook.source.as_deref()) {
        ("session_start", Some("resume")) => "resume",
        ("session_start", Some("startup")) => "fresh",
        _ => return Ok(()),
    };
    let Some(CapturedContext::Captured(context)) = envelope.map(|envelope| &envelope.context)
    else {
        return Ok(());
    };
    let (Some(path), Some(channel_id)) = (hook.transcript_path.as_deref(), context.channel_id)
    else {
        return Ok(());
    };
    let tmux = context.tmux_session.as_str();
    let nonce = context.execution_nonce.as_str();
    if context.provider != "claude"
        || context.launch_mode != mode
        || context.expected_native_session_id.as_deref() != Some(payload_session)
    {
        return Ok(());
    }
    if !discovery_done() && !hosted_execution_listed(tmux) && current_context("claude", context) {
        return Err(Unavailable(UnavailableReason::RestoreNotReady));
    }
    if hosted_launch(tmux, mode).as_deref() != Some(nonce) {
        return Ok(());
    }
    let proposal = Proposal {
        channel_id,
        provider: "claude",
        tmux_session: tmux,
        session_id: Some(payload_session),
        path,
        replaced: None,
        cause: CauseSource::Launch,
        hook: Some(hook),
    };
    let committed = with_tmux_source_authority(tmux, |_| {
        (!session_host::execution_closing(nonce)).then(|| record_source(&proposal))
    });
    let Some(committed) = committed else {
        return Err(NotDurable(NotDurableReason::ExecutionChanged));
    };
    let logged = match committed {
        Ok(Committed::Appended) => Ok(()),
        Ok(Committed::Unchanged)
            if start_log_read(channel_id, tmux, nonce, payload_session).unwrap_or(false) =>
        {
            Ok(())
        }
        Ok(other) => Err(format!("{other:?}")),
        Err(error) => Err(error.to_string()),
    };
    logged.map_err(|error| {
        tracing::warn!(tmux, %error, "resumed start not logged; the hook retries");
        NotDurable(NotDurableReason::Append)
    })
}
