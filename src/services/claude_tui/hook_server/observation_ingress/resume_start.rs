use super::NotDurableReason;
use crate::services::session_host::{self, with_tmux_source_authority};
use crate::services::tui_prompt_dedupe::binding_context::{
    BindingContext, CapturedContext, HookBindingEnvelope,
};
use crate::services::tui_prompt_dedupe::binding_events::{
    CauseSource, Committed, HookSignal, Proposal, hosted_launch, record_source, start_log_read,
};
use crate::services::tui_prompt_dedupe::hosted_execution_listed;

pub(super) fn record_or_unlisted<'a>(
    payload_session: &str,
    hook: &HookSignal,
    envelope: Option<&'a HookBindingEnvelope>,
) -> Result<Option<&'a BindingContext>, NotDurableReason> {
    let mode = match (hook.event.as_str(), hook.source.as_deref()) {
        ("session_start", Some("resume")) => "resume",
        ("session_start", Some("startup")) => "fresh",
        _ => return Ok(None),
    };
    let Some(CapturedContext::Captured(ctx)) = envelope.map(|e| &e.context) else {
        return Ok(None);
    };
    let (Some(path), Some(channel_id)) = (&hook.transcript_path, ctx.channel_id) else {
        return Ok(None);
    };
    let tmux = ctx.tmux_session.as_str();
    let nonce = ctx.execution_nonce.as_str();
    if ctx.provider != "claude"
        || ctx.launch_mode != mode
        || ctx.expected_native_session_id.as_deref() != Some(payload_session)
    {
        return Ok(None);
    }
    if !hosted_execution_listed(tmux) {
        return Ok(Some(ctx));
    }
    if hosted_launch(tmux, mode).as_deref() != Some(nonce) {
        return Ok(None);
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
        return Err(NotDurableReason::ExecutionChanged);
    };
    let logged = match committed {
        Ok(Committed::Appended) => Ok(None),
        Ok(Committed::Unchanged)
            if start_log_read(channel_id, tmux, nonce, payload_session).unwrap_or(false) =>
        {
            Ok(None)
        }
        Ok(other) => Err(format!("{other:?}")),
        Err(error) => Err(error.to_string()),
    };
    logged.map_err(|error| {
        tracing::warn!(tmux, %error, "resumed start not logged; the hook retries");
        NotDurableReason::Append
    })
}
