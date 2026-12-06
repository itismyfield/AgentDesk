use super::{ChannelId, InflightTurnState, ProviderKind, SharedData, WatcherSourceAuthority};
use crate::services::claude_tui::activity;
use crate::services::cluster::stream_relay::SourceWitness;
use crate::services::discord::{
    delivery_lease_cell::source_epoch_observer::read_source_epoch_witness,
    inflight::{RelayOwnerKind, TurnSource, save_store::save_inflight_state_if_absent_when},
    live_bridge,
    session_transition::SessionTransitionLease,
};
use crate::services::tmux_common::{TmuxSourceAuthority, try_with_tmux_source_authority};
use crate::services::tui_o::turn_mode::transcript_turns;
use poise::serenity_prelude::MessageId;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::services::discord::tmux::tmux_watcher) struct ClaudeWatcherRead {
    revision: u64,
    witness: SourceWitness,
}

impl ClaudeWatcherRead {
    pub(in crate::services::discord::tmux::tmux_watcher) fn capture(
        provider: &ProviderKind,
        session: &str,
        channel: ChannelId,
    ) -> Option<Self> {
        if *provider != ProviderKind::Claude || transcript_turns(channel.get()) {
            return None;
        }
        try_with_tmux_source_authority(session, Self::under_authority).flatten()
    }

    fn under_authority(authority: &TmuxSourceAuthority<'_>) -> Option<Self> {
        let witness = read_source_epoch_witness(authority.session());
        witness.spawn_nonce_hash?;
        Some(Self {
            revision: authority.revision()?,
            witness,
        })
    }
}

type ReacquireMessages = (Option<MessageId>, Option<MessageId>, Option<u64>);

pub(in crate::services::discord::tmux::tmux_watcher) fn reacquire_from_claude_transcript(
    shared: &SharedData,
    channel: ChannelId,
    session: &str,
    path: &str,
    source: WatcherSourceAuthority,
    range: Range<u64>,
    messages: ReacquireMessages,
) -> bool {
    let Some(read) = source.claude_read else {
        return false;
    };
    let snapshot = activity::observe(session);
    let Some(turn_floor) =
        snapshot.watcher_turn_floor(channel.get(), path.as_ref(), source.source_file, &range)
    else {
        return false;
    };
    let current = || {
        snapshot.try_current_for_watcher(|authority| {
            ClaudeWatcherRead::under_authority(authority) == Some(read)
        })
    };
    if !current() {
        return false;
    }
    let Ok(_transition) = SessionTransitionLease::try_acquire(shared, channel) else {
        return false;
    };
    let Some(_source) =
        shared.acquire_relay_frontier_mutation_for_incarnation(channel, source.reset_incarnation)
    else {
        return false;
    };
    save_reacquired_inflight(
        &ProviderKind::Claude,
        channel,
        session,
        path,
        range.start.max(turn_floor),
        messages,
        current,
    )
}

#[cfg(any(test, feature = "test-support"))]
#[allow(clippy::too_many_arguments)]
pub fn reacquire_watcher_inflight_for_active_stream(
    provider: &ProviderKind,
    channel: ChannelId,
    session: &str,
    path: &str,
    start_offset: u64,
    status_panel: Option<MessageId>,
    placeholder: Option<MessageId>,
    injected_prompt: Option<u64>,
) -> bool {
    save_reacquired_inflight(
        provider,
        channel,
        session,
        path,
        start_offset,
        (status_panel, placeholder, injected_prompt),
        || true,
    )
}

pub fn build_watcher_reacquire_inflight_state(mut state: InflightTurnState) -> InflightTurnState {
    state.request_owner_user_id = 0;
    state.user_msg_id = 0;
    state.turn_source = TurnSource::ExternalInput;
    state.set_relay_owner_kind(RelayOwnerKind::Watcher);
    state
}

fn save_reacquired_inflight(
    provider: &ProviderKind,
    channel: ChannelId,
    session: &str,
    path: &str,
    start_offset: u64,
    (status_panel, placeholder, injected_prompt): ReacquireMessages,
    current: impl FnOnce() -> bool,
) -> bool {
    if transcript_turns(channel.get()) {
        return false;
    }
    let Ok(_recovery) = live_bridge::try_recovery(provider, channel.get()) else {
        return false;
    };
    let message = placeholder.or(status_panel).map_or(0, MessageId::get);
    let mut state = build_watcher_reacquire_inflight_state(InflightTurnState::new(
        provider.clone(),
        channel.get(),
        None,
        0,
        0,
        message,
        String::new(),
        None,
        Some(session.to_owned()),
        Some(path.to_owned()),
        None,
        start_offset,
    ));
    state.status_message_id = status_panel.map(MessageId::get);
    state.injected_prompt_message_id = injected_prompt;
    save_inflight_state_if_absent_when(&state, current).unwrap_or(false)
}
