use chrono::Utc;

use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, HostedState};
use crate::services::session_host;
use crate::services::tui_o::store::clear_end::{self, Appended, ClearEnd};
use crate::services::tui_prompt_dedupe::{
    binding_context, binding_events::claude_fold::settled_pane_source,
};

pub(in super::super) fn record_hosted_clear(channel: u64, execution: &HostedExecution) {
    let owner = &execution.owner;
    if owner.provider != "claude"
        || owner.channel_id != channel.to_string()
        || !matches!(execution.state, HostedState::Bound | HostedState::Retired)
    {
        return;
    }
    let written = session_host::with_tmux_source_authority(&owner.logical_key, |authority| {
        write_hosted_clear(channel, execution, authority.session())
    });
    match written {
        Ok(Appended::Durable) => {}
        Ok(Appended::PublishedUnsynced(error)) => {
            tracing::warn!(channel, error, "Hosted clear end published unsynced");
        }
        Err(reason) => tracing::warn!(channel, reason, "Hosted clear end not recorded"),
    }
}

fn write_hosted_clear(
    channel: u64,
    execution: &HostedExecution,
    pane: &str,
) -> Result<Appended, String> {
    let nonce = &execution.execution_nonce;
    let context = binding_context::execution_context("claude", nonce)?;
    let host = binding_context::stable_host_identity().ok_or("host unavailable")?;
    let root = crate::config::runtime_root().ok_or("runtime root unavailable")?;
    if context.channel_id != Some(channel)
        || context.tmux_session != pane
        || context.owner_runtime_root != session_host::current_tmux_owner_marker()
        || context.host.as_deref() != Some(host.as_str())
        || context.owner_runtime_root != execution.owner.runtime_root
        || host != execution.owner.owner_node
    {
        return Err("ended execution has a different binding context".into());
    }
    let (source, binding_seq) =
        settled_pane_source(channel, pane, Some(nonce)).ok_or("pane source not settled")?;
    if clear_end::read(&root, channel)?.iter().any(|record| {
        record.execution_nonce == *nonce
            && record.binding_seq == binding_seq
            && record.source == source
    }) {
        return Ok(Appended::Durable);
    }
    clear_end::append(
        &root,
        ClearEnd {
            channel,
            provider: "claude".into(),
            tmux_session: pane.into(),
            execution_nonce: nonce.clone(),
            source,
            binding_seq,
            host: Some(host),
            ended_at: Utc::now(),
            basis: "confirmed_clear".into(),
        },
    )
}
