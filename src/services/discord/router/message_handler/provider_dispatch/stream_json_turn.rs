use std::num::NonZeroU64;
use std::path::PathBuf;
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
use crate::services::tui_o::store::agy_spool::{AgyReservation, AgySpool, ImessageSource};

use super::super::provider_isolation::ROUTINE_EXECUTION_MODE;
use super::StreamingTurn;

#[derive(Clone)]
pub(in crate::services::discord::router::message_handler) struct AgyForeground {
    destination: u64,
    logical_channel: u64,
    message: u64,
    nonce: Uuid,
    session_key: String,
    ready: Option<ReadyWriter>,
    imessage: Result<Option<ImessageSource>, &'static str>,
    /// `None` starts the installed `agy acp`.
    acp_launch: Option<agy_acp::Launch>,
}

#[derive(Clone)]
struct ReadyWriter {
    runtime_root: PathBuf,
    destination: u64,
    logical_channel: u64,
    generation: NonZeroU64,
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
        {
            return None;
        }
        Some(Self {
            destination: state.channel_id,
            logical_channel: state.logical_channel_id?,
            message,
            nonce: Uuid::parse_str(nonce).ok()?,
            session_key: state.session_key.clone().filter(|key| !key.is_empty())?,
            // Writer selection supplies this permit once the agy reader is wired.
            ready: None,
            imessage: Ok(None),
            acp_launch: None,
        })
    }

    pub(in crate::services::discord::router::message_handler) fn claim_matches(
        state: &InflightTurnState,
        claim: &agy_input::ClaimedInput,
    ) -> bool {
        state.channel_id == claim.selection.destination
            && state.logical_channel_id == Some(claim.selection.logical_channel)
            && state.user_msg_id == claim.message
            && state.request_owner_user_id == claim.author
            && state.agy_imessage_source_sha256.as_deref() == Some(claim.source.digest())
            && state.input_origin_ids.contains(&claim.guid)
    }

    pub(in crate::services::discord::router::message_handler) fn from_http_claim(
        inflight_saved: bool,
        state: &InflightTurnState,
        cancel: &CancelToken,
        logical_channel: Option<u64>,
    ) -> Option<Self> {
        let claim = agy_input::claimed()?;
        let bound = Self::claim_matches(state, &claim);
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
            destination: state.channel_id,
            logical_channel: ready.logical_channel,
            message: state.user_msg_id,
            nonce,
            session_key,
            ready: Some(ReadyWriter {
                runtime_root: ready.root,
                destination: ready.destination,
                logical_channel: ready.logical_channel,
                generation: ready.generation,
            }),
            imessage: exact
                .then_some(Some(claim.source))
                .ok_or("agy iMessage claim is not durable or exact"),
            acp_launch: None,
        })
    }

    pub(super) fn requires_agy(&self) -> bool {
        !matches!(self.imessage, Ok(None))
    }

    fn reserve(
        &self,
        turn: &StreamingTurn<'_>,
        request: &ProviderTurnRequest,
    ) -> Result<Option<AgySpool>, String> {
        let imessage = self.imessage.as_ref().map_err(|reason| *reason)?;
        let Some(ready) = &self.ready else {
            return Ok(None);
        };
        if ready.destination != self.destination
            || turn.channel_id != self.destination
            || ready.logical_channel != self.logical_channel
            || turn
                .cancel
                .turn_nonce()
                .and_then(|nonce| Uuid::parse_str(nonce).ok())
                != Some(self.nonce)
        {
            return Err("agy recording permit does not match the channel claim".into());
        }
        let resume = request
            .session
            .as_ref()
            .map(|token| {
                Uuid::parse_str(token.as_str()).map_err(|_| "agy recording resume id is not a UUID")
            })
            .transpose()?;
        let input = AgyReservation {
            destination: self.destination,
            logical_channel: self.logical_channel,
            message: self.message,
            nonce: self.nonce,
            session_key: &self.session_key,
            writer_generation: ready.generation,
            resume,
        };
        match imessage {
            Some(source) => AgySpool::reserve_imessage(&ready.runtime_root, input, source),
            None => AgySpool::reserve(&ready.runtime_root, input),
        }
        .map(Some)
        .map_err(|error| format!("could not reserve the agy recording: {error}"))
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
    if execution_plan(dialect, turn).driver == Driver::Acp
        && let Some(input) = &turn.agy_foreground
    {
        if cfg!(unix) && input.acp_launch.is_none() {
            return Err("agy recorded admission did not reach its writer".into());
        }

        let request = ProviderTurnRequest {
            session: None,
            ..request
        };
        let mut spool = input.reserve(turn, &request)?;
        let acp = agy_acp::AcpTurn {
            destination: turn.channel_id,
            request,
            shared_session: turn.session_id,
            launch: input.acp_launch.clone(),
            spool: spool.as_mut(),
        };
        return agy_acp::run_turn(acp, sender);
    }
    if matches!(dialect, StreamJsonDialectId::Agy)
        && let Some(input) = &turn.agy_foreground
        && let Some(mut spool) = input.reserve(turn, &request)?
    {
        return agy::execute_recorded(request, sender, &mut spool);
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
        && crate::services::agy_acp::plan::allows_input(
            true,
            turn.provider,
            turn.dispatch_type.is_some(),
        )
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
