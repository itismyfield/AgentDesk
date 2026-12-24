use std::sync::{Arc, mpsc::Sender};
use std::time::Duration;

use poise::serenity_prelude::MessageId;
use uuid::Uuid;

use crate::services::agent_protocol::StreamMessage;
use crate::services::agy_acp;
use crate::services::agy_acp::plan::{Driver, ExecutionPlan};
use crate::services::discord::inflight::InflightTurnState;
use crate::services::imsg_reply::agy_input;
use crate::services::provider::{CancelToken, ProviderKind, StreamJsonDialectId};
use crate::services::stream_json_cli::{
    ConfiguredToolPolicy, ProviderTurnRequest, dialects::agy, execute_streaming,
};
use crate::services::tui_o::store::agy_spool::ImessageSource;

use super::super::provider_isolation::ROUTINE_EXECUTION_MODE;
use super::StreamingTurn;

#[derive(Clone)]
pub(in crate::services::discord::router::message_handler) struct AgyForeground {
    logical_channel: u64,
    imessage: Result<Option<ImessageSource>, &'static str>,
}

impl AgyForeground {
    pub(in crate::services::discord::router::message_handler) fn stamp_http(
        state: &mut InflightTurnState,
    ) {
        if let Some(claim) = agy_input::claimed() {
            state.agy_imessage_source_sha256 = Some(claim.source.digest().to_string());
            state
                .input_origin_ids
                .retain(|id| crate::services::agents::origin_metadata::is_receipt_reference(id));
            state.input_origin_ids.push(claim.guid);
            state.logical_channel_id = Some(claim.selection.logical_channel);
        }
    }

    pub(in crate::services::discord::router::message_handler) fn from_claim(
        source: Option<MessageId>,
        inflight_saved: bool,
        state: &InflightTurnState,
        cancel: &CancelToken,
    ) -> Option<Self> {
        let message = source?.get();
        let nonce = cancel.turn_nonce()?;
        if state.provider_kind() != Some(ProviderKind::Antigravity)
            || !inflight_saved
            || !crate::services::tui_input::input_key::is_discord_key(message)
            || state.user_msg_id != message
            || Some(nonce) != state.turn_nonce.as_deref()
            || Uuid::parse_str(nonce).is_err()
            || state.session_key.as_deref().is_none_or(str::is_empty)
        {
            return None;
        }
        Some(Self {
            logical_channel: state.logical_channel_id?,
            imessage: Ok(None),
        })
    }

    pub(in crate::services::discord::router::message_handler) fn from_http_claim(
        inflight_saved: bool,
        state: &InflightTurnState,
        cancel: &CancelToken,
        logical_channel: Option<u64>,
    ) -> Option<Self> {
        let claim = agy_input::claimed()?;
        let bound = super::super::agy_claim::matches(state, &claim);
        let ready = claim.selection;
        let token_nonce = cancel.turn_nonce();
        let nonce = token_nonce
            .and_then(|id| Uuid::parse_str(id).ok())
            .unwrap_or_default();
        let session_key = state.session_key.clone().unwrap_or_default();
        let exact = inflight_saved
            && agy_input::ready(
                &ProviderKind::Antigravity,
                state.channel_id,
                ready.logical_channel,
            )
            .as_ref()
                == Some(&ready)
            && state.provider_kind() == Some(ProviderKind::Antigravity)
            && bound
            && logical_channel == Some(ready.logical_channel)
            && state.turn_nonce.as_deref() == token_nonce
            && !nonce.is_nil()
            && !session_key.is_empty();
        Some(Self {
            logical_channel: ready.logical_channel,
            imessage: exact
                .then_some(Some(claim.source))
                .ok_or("agy iMessage claim is not durable or exact"),
        })
    }

    pub(super) fn requires_agy(&self) -> bool {
        !matches!(self.imessage, Ok(None))
    }
}

pub(super) fn execute(
    dialect: StreamJsonDialectId,
    turn: &StreamingTurn<'_>,
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    execute_request(dialect, turn, request(turn)?, sender)
}

fn execute_request(
    dialect: StreamJsonDialectId,
    turn: &StreamingTurn<'_>,
    request: ProviderTurnRequest,
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    if execution_plan(dialect, turn).driver == Driver::Acp {
        return Err("agy recorded admission did not reach its writer".into());
    }
    if matches!(dialect, StreamJsonDialectId::Agy)
        && crate::services::platform::active_provider_context(turn.provider.as_str()).is_some_and(
            |context| context.execution_mode.as_deref() == Some(ROUTINE_EXECUTION_MODE),
        )
    {
        return agy::execute_routine(request, sender);
    }
    execute_streaming(dialect, request, sender)
}

/// The turn's execution plan at the adapter boundary. The boot-time switch is read first, so a
/// turn that stays on `-p` locks or spawns nothing extra; no recorded host is offered here yet.
fn execution_plan(dialect: StreamJsonDialectId, turn: &StreamingTurn<'_>) -> ExecutionPlan {
    let enabled = agy_acp::ENABLED.load(std::sync::atomic::Ordering::Relaxed);
    ExecutionPlan::select(enabled, enabled && acp_eligible(dialect, turn), None)
}

fn acp_eligible(dialect: StreamJsonDialectId, turn: &StreamingTurn<'_>) -> bool {
    #[cfg(unix)]
    let registered = turn.agy_foreground.as_ref().is_some_and(|input| {
        crate::services::turn_host::recorded_endpoint(turn.channel_id, input.logical_channel)
            .is_some()
    });
    #[cfg(not(unix))]
    let registered = false;
    matches!(dialect, StreamJsonDialectId::Agy)
        && turn.registration_origin == Some(false)
        && registered
        && crate::services::agy_acp::plan::allows_input(true, turn.provider, false)
}

pub(super) fn request(turn: &StreamingTurn<'_>) -> Result<ProviderTurnRequest, String> {
    ProviderTurnRequest::for_discord_turn(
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
    )
}

#[cfg(test)]
mod admission_tests;
