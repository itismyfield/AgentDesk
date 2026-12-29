use std::sync::Arc;

use crate::domain::ids::ChannelId;

use super::spawn_native_typing_indicator;
use crate::domain::provider::ProviderKind;
use crate::services::discord::SharedData;
use crate::services::discord::turn_finalizer::execution_context::ExecutionContext;
use crate::services::session_host::surface_policy::uses_relay;
use crate::services::turn_host::TurnHost;

pub fn start_launched_turn(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    turn: &ExecutionContext,
    host: &TurnHost,
) {
    if turn.silent_turn {
        return;
    }
    let tui = matches!(host, TurnHost::Hosted(_))
        && matches!(provider, ProviderKind::Claude | ProviderKind::Codex)
        && !uses_relay(provider, turn.channel_id);
    start(shared, provider, turn, tui);
}

fn start(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    turn: &ExecutionContext,
    channel_tui: bool,
) {
    let Some(http) = crate::services::discord::outbound::bot_http::bot(&shared.http) else {
        return;
    };
    let episode = turn
        .turn_nonce
        .as_deref()
        .filter(|_| uses_relay(provider, turn.channel_id))
        .and_then(|nonce| nonce.parse().ok());
    spawn_native_typing_indicator(
        shared,
        http,
        ChannelId::new(turn.channel_id),
        (turn.user_msg_id, episode),
        channel_tui.then(|| provider.clone()),
    );
}
