//! Extracted from `services::discord::health` (#3038 Phase A) — verbatim
//! move; behavior unchanged. Headless agent-turn reserve/start API
//! (reservation channel/turn-id invariants).

use std::sync::Arc;

use poise::serenity_prelude as serenity;
use serenity::ChannelId;

use super::runtime_resolve::resolve_direct_channel_shared;
use super::{HealthRegistry, ThreadTurnRuntime};
use crate::services::discord::SharedData;
use crate::services::discord::router;
use crate::services::provider::ProviderKind;

pub async fn start_headless_agent_turn(
    registry: &HealthRegistry,
    channel_id: ChannelId,
    owner_provider: ProviderKind,
    prompt: String,
    source: Option<String>,
    metadata: Option<serde_json::Value>,
    channel_name_hint: Option<String>,
) -> Result<router::HeadlessTurnStartOutcome, router::HeadlessTurnStartError> {
    let reservation = reserve_headless_agent_turn(channel_id);
    start_reserved_headless_agent_turn(
        registry,
        channel_id,
        owner_provider,
        prompt,
        source,
        metadata,
        channel_name_hint,
        reservation,
    )
    .await
}

#[derive(Debug, Clone)]
pub struct HeadlessAgentTurnReservation {
    channel_id: ChannelId,
    turn_id: String,
    inner: router::HeadlessTurnReservation,
}

impl HeadlessAgentTurnReservation {
    pub fn turn_id(&self) -> &str {
        &self.turn_id
    }
}

pub fn reserve_headless_agent_turn(channel_id: ChannelId) -> HeadlessAgentTurnReservation {
    let inner = router::reserve_headless_turn();
    HeadlessAgentTurnReservation {
        channel_id,
        turn_id: inner.turn_id(channel_id),
        inner,
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn start_reserved_headless_agent_turn(
    registry: &HealthRegistry,
    channel_id: ChannelId,
    owner_provider: ProviderKind,
    prompt: String,
    source: Option<String>,
    metadata: Option<serde_json::Value>,
    channel_name_hint: Option<String>,
    reservation: HeadlessAgentTurnReservation,
) -> Result<router::HeadlessTurnStartOutcome, router::HeadlessTurnStartError> {
    if reservation.channel_id != channel_id {
        return Err(router::HeadlessTurnStartError::Internal(format!(
            "headless turn reservation channel mismatch: reserved {} but starting {}",
            reservation.channel_id.get(),
            channel_id.get()
        )));
    }

    let shared = resolve_direct_channel_shared(registry, channel_id, &owner_provider)
        .await
        .map_err(router::HeadlessTurnStartError::Internal)?;

    start_reserved_headless_agent_turn_with_shared(
        shared,
        channel_id,
        owner_provider,
        prompt,
        source,
        metadata,
        channel_name_hint,
        None,
        None,
        reservation,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn start_reserved_headless_agent_turn_with_owner_channel(
    registry: &HealthRegistry,
    owner_channel_id: ChannelId,
    turn_channel_id: ChannelId,
    owner_provider: ProviderKind,
    prompt: String,
    source: Option<String>,
    metadata: Option<serde_json::Value>,
    channel_name_hint: Option<String>,
    // #5: When set, this synthetic label drives the routine's DISTINCT tmux
    // session while `channel_name_hint` carries the agent's REAL primary
    // channel/alias so workspace resolution succeeds. Non-routine callers pass
    // `None` for identical behavior.
    tmux_session_label: Option<String>,
    reservation: HeadlessAgentTurnReservation,
) -> Result<router::HeadlessTurnStartOutcome, router::HeadlessTurnStartError> {
    if reservation.channel_id != turn_channel_id {
        return Err(router::HeadlessTurnStartError::Internal(format!(
            "headless turn reservation channel mismatch: reserved {} but starting {}",
            reservation.channel_id.get(),
            turn_channel_id.get()
        )));
    }

    let shared = resolve_direct_channel_shared(registry, owner_channel_id, &owner_provider)
        .await
        .map_err(router::HeadlessTurnStartError::Internal)?;

    start_reserved_headless_agent_turn_with_shared(
        shared,
        turn_channel_id,
        owner_provider,
        prompt,
        source,
        metadata,
        channel_name_hint,
        tmux_session_label,
        Some(false),
        reservation,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn start_reserved_headless_agent_turn_with_shared(
    shared: Arc<SharedData>,
    channel_id: ChannelId,
    _owner_provider: ProviderKind,
    prompt: String,
    source: Option<String>,
    metadata: Option<serde_json::Value>,
    channel_name_hint: Option<String>,
    // #5: synthetic tmux-session label for routine turns; forwarded to the
    // router so the routine keeps a distinct tmux session while
    // `channel_name_hint` stays the real channel for workspace resolution.
    // `None` for non-routine callers.
    tmux_session_label: Option<String>,
    is_dm_hint: Option<bool>,
    reservation: HeadlessAgentTurnReservation,
) -> Result<router::HeadlessTurnStartOutcome, router::HeadlessTurnStartError> {
    if reservation.channel_id != channel_id {
        return Err(router::HeadlessTurnStartError::Internal(format!(
            "headless turn reservation channel mismatch: reserved {} but starting {}",
            reservation.channel_id.get(),
            channel_id.get()
        )));
    }

    let ctx = shared
        .http
        .cached_serenity_ctx
        .get()
        .cloned()
        .ok_or_else(|| {
            router::HeadlessTurnStartError::Internal(format!(
                "provider runtime is not ready for channel {}",
                channel_id.get()
            ))
        })?;
    let token = shared
        .http
        .cached_bot_token
        .get()
        .cloned()
        .or_else(|| crate::services::discord::resolve_discord_token_by_hash(&shared.token_hash))
        .ok_or_else(|| {
            router::HeadlessTurnStartError::Internal(format!(
                "provider token unavailable for channel {}",
                channel_id.get()
            ))
        })?;

    // The router derives its outcome id from this same opaque reservation.
    // Keep mismatches as a debug invariant instead of a post-spawn error: an
    // error after `Started` would invite callers to launch a duplicate retry.
    let expected_turn_id = reservation.turn_id.clone();
    let outcome = router::start_reserved_headless_turn(
        &ctx,
        channel_id,
        &prompt,
        source.as_deref().unwrap_or("system"),
        &shared,
        &token,
        source.as_deref(),
        metadata,
        channel_name_hint,
        tmux_session_label,
        is_dm_hint,
        reservation.inner,
    )
    .await?;

    if outcome.turn_id != expected_turn_id {
        tracing::error!(
            expected_turn_id = %expected_turn_id,
            actual_turn_id = %outcome.turn_id,
            "reserved headless turn returned an unexpected id after start; caller must fail closed"
        );
    }

    Ok(outcome)
}

impl ThreadTurnRuntime {
    pub(crate) async fn start(
        self,
        prompt: String,
        source: Option<String>,
        metadata: Option<serde_json::Value>,
    ) -> Result<router::HeadlessTurnStartOutcome, router::HeadlessTurnStartError> {
        if ["routine_id", "routine_run_id", "routine_run_mode"]
            .iter()
            .any(|key| {
                metadata
                    .as_ref()
                    .is_some_and(|value| value.get(*key).is_some())
            })
        {
            return Err(router::HeadlessTurnStartError::InvalidTarget(
                "thread input cannot select a separate execution".into(),
            ));
        }
        self.check_live()
            .await
            .map_err(|error| router::HeadlessTurnStartError::Internal(error.into()))?;
        let channel = self.channel;
        let provider = self.shared.provider.clone();
        let metadata = Some(self.scope_metadata(metadata));
        start_reserved_headless_agent_turn_with_shared(
            self.shared,
            channel,
            provider,
            prompt,
            source,
            metadata,
            None,
            None,
            Some(false),
            reserve_headless_agent_turn(channel),
        )
        .await
    }
}
