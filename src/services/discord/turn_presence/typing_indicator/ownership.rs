//! Only a channel-scoped provider TUI turn can hand its typing to presence.

use std::sync::Arc;

use poise::serenity_prelude::{ChannelId, Http};

use super::spawn_native_typing_indicator;
use crate::services::discord::SharedData;
use crate::services::discord::turn_finalizer::execution_context::ExecutionContext;
use crate::services::provider::ProviderKind;
use crate::services::turn_host::TurnHost;

pub fn start_launched_turn(
    shared: &Arc<SharedData>,
    http: Arc<Http>,
    provider: &ProviderKind,
    turn: &ExecutionContext,
    host: &TurnHost,
) {
    if turn.silent_turn {
        return;
    }
    let tui = matches!(host, TurnHost::Hosted(_))
        && matches!(provider, ProviderKind::Claude | ProviderKind::Codex);
    start(shared, http, provider, turn, tui);
}

fn start(
    shared: &Arc<SharedData>,
    http: Arc<Http>,
    provider: &ProviderKind,
    turn: &ExecutionContext,
    channel_tui: bool,
) {
    let episode = match provider {
        ProviderKind::Antigravity => turn
            .turn_nonce
            .as_deref()
            .and_then(|nonce| nonce.parse().ok()),
        _ => None,
    };
    spawn_native_typing_indicator(
        shared,
        http,
        ChannelId::new(turn.channel_id),
        (turn.user_msg_id, episode),
        channel_tui.then(|| provider.clone()),
    );
}
