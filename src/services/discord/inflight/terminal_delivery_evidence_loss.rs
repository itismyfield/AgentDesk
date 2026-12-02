//! Operator-visible routing for terminal-delivery evidence loss (#5025).

use serenity::all::{ChannelId, MessageId};

use super::{GuardedSaveOutcome, WatcherTerminalCommitOutcome};
use crate::services::provider::ProviderKind;

pub(in crate::services::discord) struct WatcherEvidenceLossContext<'a> {
    pub(in crate::services::discord) provider: &'a ProviderKind,
    pub(in crate::services::discord) channel_id: ChannelId,
    pub(in crate::services::discord) tmux_session_name: &'a str,
    pub(in crate::services::discord) expected_user_msg_id: u64,
    pub(in crate::services::discord) last_offset: u64,
    pub(in crate::services::discord) turn_data_start_offset: u64,
}

pub(in crate::services::discord) fn warn_for_watcher_terminal_commit_outcome(
    outcome: WatcherTerminalCommitOutcome,
    ctx: WatcherEvidenceLossContext<'_>,
) -> bool {
    match outcome {
        WatcherTerminalCommitOutcome::Committed => true,
        WatcherTerminalCommitOutcome::Skipped => {
            tracing::warn!(
                provider = %ctx.provider.as_str(),
                channel_id = ctx.channel_id.get(),
                tmux_session = %ctx.tmux_session_name,
                expected_user_msg_id = ctx.expected_user_msg_id,
                last_offset = ctx.last_offset,
                turn_data_start_offset = ctx.turn_data_start_offset,
                "watcher relayed a terminal answer but the inflight identity guard refused the commit; this turn's delivery evidence is lost (row will read as undelivered)"
            );
            false
        }
        WatcherTerminalCommitOutcome::IoError => {
            tracing::warn!(
                provider = %ctx.provider.as_str(),
                channel_id = ctx.channel_id.get(),
                tmux_session = %ctx.tmux_session_name,
                "watcher failed to mirror committed terminal delivery into inflight state"
            );
            false
        }
    }
}

pub(in crate::services::discord) struct BridgeEvidenceLossContext<'a> {
    pub(in crate::services::discord) provider: &'a ProviderKind,
    pub(in crate::services::discord) channel_id: ChannelId,
    pub(in crate::services::discord) current_msg_id: MessageId,
    pub(in crate::services::discord) response_sent_offset: usize,
}

pub(in crate::services::discord) fn warn_for_bridge_terminal_mirror_outcome(
    outcome: GuardedSaveOutcome,
    ctx: BridgeEvidenceLossContext<'_>,
) {
    match outcome {
        GuardedSaveOutcome::Saved | GuardedSaveOutcome::RowAbsent => {}
        GuardedSaveOutcome::AuthorityPinned
        | GuardedSaveOutcome::Unnameable
        | GuardedSaveOutcome::SuccessorOwned => {
            tracing::warn!(
                provider = %ctx.provider.as_str(),
                channel_id = ctx.channel_id.get(),
                current_msg_id = ctx.current_msg_id.get(),
                response_sent_offset = ctx.response_sent_offset,
                "turn bridge delivered the terminal answer but could not mirror terminal_delivery_committed: the inflight row is owned by a different turn identity, so this turn's delivery evidence is lost (row will read as undelivered)"
            );
        }
        GuardedSaveOutcome::IoError => {
            tracing::warn!(
                provider = %ctx.provider.as_str(),
                channel_id = ctx.channel_id.get(),
                "turn bridge failed to mirror committed terminal delivery before cleanup"
            );
        }
    }
}
