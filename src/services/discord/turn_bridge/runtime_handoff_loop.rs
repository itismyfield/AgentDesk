//! Runtime handoff stream-loop arms for `turn_bridge::spawn_turn_bridge`.

use super::*;
use crate::services::agent_protocol::RuntimeHandoff;
#[cfg(any(test, feature = "test-support"))]
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::inflight::GuardedSaveOutcome;
use guarded_save::{RuntimeLocator, tmux_ready_state_dirty_after_guarded_save};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeHandoffLoopMessage {
    RuntimeReady { handoff: RuntimeHandoff },
    OutputOffset { offset: u64 },
}

impl RuntimeHandoffLoopMessage {
    pub(super) fn into_stream_message(self) -> StreamMessage {
        match self {
            Self::RuntimeReady { handoff } => StreamMessage::RuntimeReady { handoff },
            Self::OutputOffset { offset } => StreamMessage::OutputOffset { offset },
        }
    }
}

pub struct RuntimeHandoffLoopOutcome {
    pub(super) guarded_save_outcome: Option<GuardedSaveOutcome>,
    pub(super) retry_message: Option<RuntimeHandoffLoopMessage>,
}

pub struct RuntimeHandoffLoopContext<'a> {
    pub shared_owned: &'a Arc<SharedData>,
    pub provider: &'a ProviderKind,
    pub channel_id: ChannelId,
    pub done: bool,
    pub adk_session_name: &'a Option<String>,
    pub captured_nonce: Option<&'a str>,
}

pub struct RuntimeHandoffLoopState<'a> {
    pub terminal_control_ready_observed: &'a mut bool,
    pub tmux_last_offset: &'a mut Option<u64>,
    pub inflight_state: &'a mut InflightTurnState,
    pub watcher_owner_channel_id: &'a mut ChannelId,
    pub state_dirty: &'a mut bool,
    pub terminal_control_drain_until: &'a mut Option<std::time::Instant>,
    pub last_activity_heartbeat_at: &'a mut Option<std::time::Instant>,
}

pub mod guarded_save;
#[cfg(any(test, feature = "test-support"))]
pub mod handoff_fixture_test_support;
#[cfg(test)]
pub(in crate::services::discord) mod tests;

pub async fn handle_runtime_handoff_loop_message(
    message: RuntimeHandoffLoopMessage,
    ctx: RuntimeHandoffLoopContext<'_>,
    state: RuntimeHandoffLoopState<'_>,
) -> RuntimeHandoffLoopOutcome {
    let inflight = state.inflight_state;
    if !inflight.owned_by_turn_nonce(ctx.captured_nonce) {
        return RuntimeHandoffLoopOutcome {
            guarded_save_outcome: Some(GuardedSaveOutcome::SuccessorOwned),
            retry_message: None,
        };
    }
    let locator = match &message {
        RuntimeHandoffLoopMessage::OutputOffset { offset } => {
            *state.tmux_last_offset = Some(*offset);
            inflight.last_offset = *offset;
            maybe_refresh_active_turn_activity_heartbeat(
                ctx.shared_owned.as_ref(),
                ctx.provider,
                inflight,
                ctx.adk_session_name.as_deref(),
                state.last_activity_heartbeat_at,
            )
            .await;
            *state.state_dirty = true;
            return RuntimeHandoffLoopOutcome {
                guarded_save_outcome: None,
                retry_message: None,
            };
        }
        RuntimeHandoffLoopMessage::RuntimeReady { handoff } => {
            RuntimeLocator::from_handoff(handoff.clone())
        }
    };
    let last_offset = locator.last_offset;
    let outcome = locator.stamp(inflight, ctx.channel_id);
    if outcome != GuardedSaveOutcome::IoError {
        *state.terminal_control_ready_observed = true;
        if outcome == GuardedSaveOutcome::Saved {
            *state.tmux_last_offset = Some(inflight.last_offset);
            *state.watcher_owner_channel_id = ChannelId::new(
                inflight
                    .watcher_owner_channel_id
                    .unwrap_or(ctx.channel_id.get()),
            );
        } else {
            *state.tmux_last_offset = Some(last_offset);
        }
        *state.state_dirty =
            tmux_ready_state_dirty_after_guarded_save(*state.state_dirty, Some(outcome));
        if ctx.done {
            *state.terminal_control_drain_until = None;
        }
    }
    RuntimeHandoffLoopOutcome {
        retry_message: (outcome == GuardedSaveOutcome::IoError).then_some(message),
        guarded_save_outcome: Some(outcome),
    }
}

#[cfg(all(any(test, feature = "test-support"), unix))]
#[path = "runtime_handoff_loop/codex_replacement_fixture_test_support.rs"]
mod codex_replacement_fixture_tests;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use codex_replacement_fixture_tests::stamp_codex_replacement_for_test;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[path = "runtime_handoff_loop/read_error_fallback_test_support.rs"]
mod read_error_fallback_test_support;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use read_error_fallback_test_support::stamp_failed_followup_read_for_test;
