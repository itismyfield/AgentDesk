use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use crate::domain::provider::ProviderKind;
use crate::services::discord::SharedData;
use crate::services::discord::shared_state::{PortFuture, PromoteBlockedFuture, RouterPorts};

pub(in crate::services::discord) const ROUTER_PORTS: RouterPorts = RouterPorts {
    #[cfg(unix)]
    agy_compact: |ctx, shared, token, channel, author| Box::pin(async move {
        let reservation = super::HeadlessTurnReservation::agy_compact(shared, channel).await?;
        super::start_reserved_headless_turn_with_owner(
            ctx, channel, "/compact", &author.name, author.id, shared, token, None, None, None, None, reservation,
        ).await
    }),
    #[cfg(unix)]
    open_conversation: |ctx, shared, token, channel, author| Box::pin(super::start_reserved_headless_turn_with_owner(
        ctx, channel, "", &author.name, author.id, shared, token, None, None, None, None,
        super::HeadlessTurnReservation::opening(),
    )),
    #[cfg(unix)]
    owner_wake: super::message_handler::owner_wake,
    promote_readiness_blocked,
    owned_original: super::input_payload::owned_original,
    #[cfg(unix)]
    attach_restarted_hosted_source: |pool, row, channel, reader| {
        Box::pin(crate::services::discord::tui_prompt_relay::hosted_source::attach_restarted_hosted_source(
            pool, row, channel, reader,
        ))
    },
    #[cfg(unix)]
    rehydrate_codex_rollout: crate::services::discord::tui_prompt_relay::rehydration::codex_tui_rehydrated_binding_from_rollout_path,
    #[cfg(unix)]
    other_session_claimed_claude_transcripts: crate::services::discord::tui_prompt_relay::other_session_claimed_transcripts,
    #[cfg(unix)]
    resolve_rehydrated_claude_channel: crate::services::discord::tui_prompt_relay::resolve_rehydrated_claude_tmux_channel_id,
    #[cfg(unix)]
    claude_tui_launch_context: crate::services::discord::tui_prompt_relay::claude_tui_launch_context,
    #[cfg(unix)]
    owner_start_session_key,
};

fn promote_readiness_blocked<'a>(
    shared: &'a Arc<SharedData>,
    provider: &'a ProviderKind,
    channel: ChannelId,
) -> PromoteBlockedFuture<'a> {
    Box::pin(super::hosted_tui_promote_readiness_blocked(
        shared, provider, channel,
    ))
}

#[cfg(unix)]
fn owner_start_session_key<'a>(
    shared: &'a Arc<SharedData>,
    channel: ChannelId,
    context: &'a serde_json::Value,
) -> PortFuture<'a, Option<String>> {
    Box::pin(super::message_handler::owner_start_session_key(
        shared, channel, context,
    ))
}
