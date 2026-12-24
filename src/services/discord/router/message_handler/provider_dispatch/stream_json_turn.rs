use std::sync::{Arc, mpsc::Sender};
use std::time::Duration;

use crate::services::agent_protocol::StreamMessage;
use crate::services::provider::StreamJsonDialectId;
use crate::services::stream_json_cli::{
    ConfiguredToolPolicy, ProviderTurnRequest, execute_streaming,
};

use super::StreamingTurn;

pub(super) fn execute(
    dialect: StreamJsonDialectId,
    turn: &StreamingTurn<'_>,
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    let request = ProviderTurnRequest::for_discord_turn(
        turn.provider.clone(),
        turn.prompt.to_string(),
        turn.system_prompt.map(str::to_string),
        ConfiguredToolPolicy::from_legacy_allowed_tools(turn.allowed_tools),
        turn.model.map(str::to_string),
        turn.working_dir.into(),
        turn.session_id,
        turn.force_fresh,
        Duration::from_secs(300),
        Some(Arc::clone(&turn.cancel)),
        Some(turn.channel_id),
    )?;
    execute_streaming(dialect, request, sender)
}

#[cfg(test)]
mod admission_tests;
