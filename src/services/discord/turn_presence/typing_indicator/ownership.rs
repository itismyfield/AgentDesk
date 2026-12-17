//! Only a channel-scoped provider TUI turn can hand its typing to presence.

use std::sync::Arc;

use poise::serenity_prelude::{ChannelId, Http};

use super::spawn_native_typing_indicator;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::{SharedData, channel_effects, inflight::InflightTurnState};
use crate::services::provider::ProviderKind;
use crate::services::turn_host::TurnHost;

pub fn start_launched_turn(
    shared: &Arc<SharedData>,
    http: Arc<Http>,
    provider: &ProviderKind,
    state: &InflightTurnState,
    host: &TurnHost,
    channel_execution: bool,
) {
    if state.silent_turn {
        return;
    }
    let tui = match host {
        TurnHost::Herdr(_) => matches!(provider, ProviderKind::Claude | ProviderKind::Codex),
        TurnHost::Tmux | TurnHost::Return(_) => state
            .runtime_kind
            .is_some_and(|runtime| provider_tui(provider, runtime)),
        TurnHost::Refused(_) => false,
    };
    start(shared, http, provider, state, channel_execution && tui);
}

pub(in crate::services::discord) fn start_restored_turn(
    shared: &Arc<SharedData>,
    http: Arc<Http>,
    provider: &ProviderKind,
    state: &InflightTurnState,
) {
    if state.silent_turn {
        return;
    }
    let channel_tui = provider_tui(provider, state.runtime_kind_for_recovery())
        && !channel_effects::for_rows(&[Some(state)]).suppressed();
    start(shared, http, provider, state, channel_tui);
}

fn provider_tui(provider: &ProviderKind, runtime: RuntimeHandoffKind) -> bool {
    matches!(
        (provider, runtime),
        (ProviderKind::Claude, RuntimeHandoffKind::ClaudeTui)
            | (ProviderKind::Codex, RuntimeHandoffKind::CodexTui)
    )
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
