use super::NotDurableReason;
use crate::services::session_host::{self, with_tmux_source_authority};
use crate::services::tui_prompt_dedupe::binding_context::{CapturedContext, HookBindingEnvelope};
use crate::services::tui_prompt_dedupe::binding_events::{
    CauseSource, Committed, HookSignal, Proposal, herdr_launch, record_source, start_log_read,
};

pub(super) fn record(
    payload_session: &str,
    hook: &HookSignal,
    envelope: Option<&HookBindingEnvelope>,
) -> Result<(), NotDurableReason> {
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
    let own = context.provider == "claude"
        && context.launch_mode == mode
        && context.expected_native_session_id.as_deref() == Some(payload_session)
        && herdr_launch(&context.tmux_session, mode).as_deref()
            == Some(context.execution_nonce.as_str());
    if !own {
        return Ok(());
    }
    let tmux = context.tmux_session.as_str();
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
    let nonce = context.execution_nonce.as_str();
    // A start logged once a termination chose this execution would name a pane about to close.
    let committed = with_tmux_source_authority(tmux, |_| {
        (!session_host::execution_closing(nonce)).then(|| record_source(&proposal))
    });
    let Some(committed) = committed else {
        return Err(NotDurableReason::ExecutionChanged);
    };
    // Only a record of this execution's start answers the hook; anything else is retried.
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
        NotDurableReason::Append
    })
}
