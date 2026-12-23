//! Only a channel-scoped provider TUI turn can hand its typing to presence.

use std::sync::Arc;

use poise::serenity_prelude::{ChannelId, Http};

use super::spawn_native_typing_indicator;
use crate::services::discord::{SharedData, inflight::InflightTurnState};
use crate::services::provider::ProviderKind;
use crate::services::turn_host::TurnHost;

pub fn start_launched_turn(
    shared: &Arc<SharedData>,
    http: Arc<Http>,
    provider: &ProviderKind,
    state: &InflightTurnState,
    host: &TurnHost,
) {
    if state.silent_turn {
        return;
    }
    let tui = matches!(host, TurnHost::Hosted(_))
        && matches!(provider, ProviderKind::Claude | ProviderKind::Codex);
    start(shared, http, provider, state, tui);
}

fn start(
    shared: &Arc<SharedData>,
    http: Arc<Http>,
    provider: &ProviderKind,
    state: &InflightTurnState,
    channel_tui: bool,
) {
    let episode = match provider {
        ProviderKind::Antigravity => state
            .turn_nonce
            .as_deref()
            .and_then(|nonce| nonce.parse().ok()),
        _ => None,
    };
    spawn_native_typing_indicator(
        shared,
        http,
        ChannelId::new(state.channel_id),
        (state.effective_finalizer_turn_id(), episode),
        channel_tui.then(|| provider.clone()),
    );
}
