//! Reobserves an existing Codex Pending execution and its own binding log.
use super::*;
use crate::services::herdr_launch::unplaced::{self, Resolution, Unplaced};
use crate::services::tui_prompt_dedupe::binding_events::{
    BindingCause, BindingTarget, binding_events_since,
};

/// A Pending execution whose first prompt never reached its composer: no hook of it is logged and
/// no hold is left. A pane without evidence is only probed again, never created.
pub(super) fn pending_launch(
    turn: &CodexHerdrTurn<'_>,
    runtime: &Handle,
    ports: &dyn CodexHerdrPorts,
    record: &HostedExecution,
) -> Result<String, String> {
    let nonce = &record.execution_nonce;
    if hook_logged(turn, nonce)? {
        return Err(format!(
            "herdr turn: pending codex execution {nonce} already took its first prompt"
        ));
    }
    if record.location.is_none() && record.expected.is_none() {
        let target = Unplaced {
            pool: turn.pool,
            owner: &turn.owner,
            nonce,
            endpoint: &turn.endpoint,
            host: ports.launch_host().ok_or("herdr turn: no launch host")?,
            quiet: unplaced::quiet(),
            close_unrecorded: ports.owner_port().close_unrecorded,
        };
        let lease = ports.unplaced_lease(&turn.owner);
        return match unplaced::resolve_for_turn(runtime, lease, target)? {
            Resolution::Retired => fresh_launch(turn, runtime, ports),
            _ => Ok(nonce.clone()),
        };
    }
    if record.expected.is_none() {
        let host = ports.launch_host().ok_or("herdr turn: no launch host")?;
        let never = |_: &PreparedIncarnation| -> Result<HerdrLaunchCommand, String> {
            Err("a pending pane is never created again".into())
        };
        let launch = launch_of(turn, None, ports, ports.owner_port())?;
        launched(runtime.block_on(launch_herdr_session(turn.pool, launch, never, host)))?;
    }
    Ok(nonce.clone())
}

/// Whether any hook of execution `nonce` reached the pane's log; Codex sends its first hook only
/// with the first prompt. An unreadable log counts as one.
fn hook_logged(turn: &CodexHerdrTurn<'_>, nonce: &str) -> Result<bool, String> {
    let events = binding_events_since(turn.channel_id, 0)
        .map_err(|error| format!("herdr turn: binding log unreadable: {error}"))?;
    let logical = turn.owner.logical_key.as_str();
    Ok(events.iter().any(|event| {
        event.tmux_session == logical && event.execution_nonce.as_deref() == Some(nonce)
    }))
}

/// The source execution `nonce`'s own startup/resume hook recorded, while it is the pane's
/// latest record; refusal audits do not move the pane.
pub(super) fn logged_source(turn: &CodexHerdrTurn<'_>, nonce: &str) -> Option<SourceId> {
    let logical = turn.owner.logical_key.as_str();
    let events = binding_events_since(turn.channel_id, 0).ok()?;
    let moved = |event: &_| !matches!(event, BindingTarget::Rejected { .. });
    let latest = events
        .into_iter()
        .rev()
        .filter(|event| event.tmux_session == logical)
        .find(|event| moved(&event.new))?;
    let own = latest.provider == "codex"
        && latest.execution_nonce.as_deref() == Some(nonce)
        && latest.cause == match crate::services::tui_prompt_dedupe::binding_context::herdr_resume::pending_start(nonce).ok()? {
            Some(_) => BindingCause::Resume,
            None => BindingCause::Startup,
        };
    match latest.new {
        BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } if own => {
            Some(source)
        }
        _ => None,
    }
}

/// The row's execution while it is still `nonce`'s.
pub(super) fn current_record(
    turn: &CodexHerdrTurn<'_>,
    runtime: &Handle,
    nonce: &str,
) -> Result<HostedExecution, String> {
    match runtime.block_on(load(turn.pool, &turn.owner)) {
        HostedLookup::Found(found) => match found.record {
            HostedRecord::Known(record) if record.execution_nonce == nonce => Ok(record),
            other => Err(format!("herdr turn: row moved on: {other:?}")),
        },
        other => Err(format!("herdr turn: row unreadable: {other:?}")),
    }
}
