#![cfg(unix)]
use std::sync::Arc;

use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
use crate::services::claude_tui::host_input::busy::{self, BusyObservation, BusyState};
use crate::services::codex_tui::signal::CodexPane;
use crate::services::turn_host::{HerdrTurnPlan, TurnHost};
use adk_runtime::services::session_host::registry::CoreExecution;

/// A Bound row's pane on the host that runs it, its physical writer and attempt target.
pub fn bound_pane(plan: &HerdrTurnPlan) -> Option<(Arc<dyn CodexPane>, String, serde_json::Value)> {
    let HostedRecord::Known(record) = &plan.row.as_ref()?.record else {
        return None;
    };
    let at = record
        .location
        .as_ref()
        .filter(|_| record.state == HostedState::Bound)?;
    let pane: Arc<dyn CodexPane> = match CoreExecution::of(record) {
        Some(core) => Arc::new(core),
        None => Arc::new(crate::services::session_host::herdr_endpoints().target(record)?),
    };
    let target = serde_json::json!({"host":at.host,"owner":record.owner.logical_key,"root":at.socket_addr,"execution_nonce":record.execution_nonce});
    Some((pane, format!("{}#{}", at.socket_addr, at.pane_id), target))
}

/// Observes the supplied host without resolving a replacement execution.
pub fn observe_busy(
    channel: u64,
    logical: &str,
    host: &TurnHost,
    token_hash: &str,
) -> BusyObservation {
    let plan = match host {
        TurnHost::Hosted(plan) => plan,
        // Lifecycle refusals and returns keep the existing driver's recovery policy.
        TurnHost::NonTerminal | TurnHost::StreamJson | TurnHost::Refused(_) => {
            return BusyObservation::only(BusyState::Idle);
        }
    };
    let Some(row) = plan.row.as_ref() else {
        return BusyObservation::only(BusyState::Idle);
    };
    let record = match &row.record {
        HostedRecord::Unknown(_) => return BusyObservation::only(BusyState::Held),
        HostedRecord::Known(record) if record.state == HostedState::Bound => record,
        _ => return BusyObservation::only(BusyState::Idle),
    };
    let runtime_root = crate::config::runtime_root();
    if token_hash.is_empty()
        || record.owner.discord_token_hash != token_hash
        || record.owner.owner_node != plan.endpoint.execution_node
        || runtime_root.as_deref() != Some(std::path::Path::new(&record.owner.runtime_root))
        || record.owner.provider != "claude"
        || record.owner.logical_key != logical
        || record.owner.channel_id != channel.to_string()
    {
        return BusyObservation::only(BusyState::Held);
    }
    let Some((pane, writer, target)) = bound_pane(plan) else {
        return BusyObservation::only(BusyState::Held);
    };
    busy::observe_herdr(
        (channel, logical, &record.execution_nonce),
        (pane, writer, target),
        busy_output_ready,
    )
}

fn busy_output_ready(channel: u64) -> bool {
    crate::services::tui_o::cutover::peek_o_owns_tui_output_for_channel(
        channel,
        Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui),
    ) == Ok(true)
        && crate::services::tui_o::writer::host::channel_accepts(channel)
}
