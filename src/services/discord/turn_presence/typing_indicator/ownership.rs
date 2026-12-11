//! Only a channel-scoped provider TUI turn can hand its typing to presence.

use std::sync::Arc;

use poise::serenity_prelude::{ChannelId, Http};

use super::spawn_native_typing_indicator;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::{SharedData, inflight::InflightTurnState, scheduled_turn};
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

pub(in crate::services::discord) async fn start_restored_turn(
    shared: &Arc<SharedData>,
    http: Arc<Http>,
    provider: &ProviderKind,
    state: &InflightTurnState,
) {
    if state.silent_turn {
        return;
    }
    let channel_tui = provider_tui(provider, state.runtime_kind_for_recovery())
        && !scheduled_turn::channel_effects(shared.pg_pool.as_ref(), &[Some(state)])
            .await
            .suppressed();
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
    spawn_native_typing_indicator(
        shared,
        http,
        ChannelId::new(state.channel_id),
        state.effective_finalizer_turn_id(),
        channel_tui.then(|| provider.clone()),
    );
}
