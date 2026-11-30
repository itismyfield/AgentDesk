use std::sync::Arc;

use super::{ChannelMailboxHandle, MailboxUnreachable, RecoveryDoneSignal, spawn_channel_mailbox};
use crate::services::provider::ProviderKind;
use poise::serenity_prelude::ChannelId;

pub(super) async fn assert_turn_queries_unreachable(handle: &ChannelMailboxHandle) {
    assert_eq!(handle.has_active_turn().await, Err(MailboxUnreachable));
    assert_eq!(
        handle.has_blocking_active_turn().await,
        Err(MailboxUnreachable)
    );
    assert!(matches!(
        handle.cancel_token().await,
        Err(MailboxUnreachable)
    ));
}

pub(super) fn live_mailbox(channel_id: u64) -> ChannelMailboxHandle {
    spawn_channel_mailbox(
        ChannelId::new(channel_id),
        Default::default(),
        Arc::new(RecoveryDoneSignal::new()),
    )
}

pub(super) fn flat_queue_path(channel_id: u64) -> std::path::PathBuf {
    crate::services::discord::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join(ProviderKind::Claude.as_str())
        .join(format!("{channel_id}.json"))
}
