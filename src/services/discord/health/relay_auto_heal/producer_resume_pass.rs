use super::*;
use crate::services::discord::health::tick_mailboxes::TickMailboxes;
use crate::services::discord::turn_evidence;

pub(in crate::services::discord::health) async fn run_producer_resume_pass(
    registry: &HealthRegistry,
    provider: &ProviderKind,
    tick: &TickMailboxes,
) -> usize {
    let mut applied = 0usize;
    for (shared, mailboxes) in tick.mailboxes() {
        let mut redrive_channels = std::collections::HashSet::new();
        for (&channel_id, mailbox) in mailboxes {
            redrive_channels.insert(channel_id);
            #[cfg(unix)]
            if provider == &ProviderKind::Codex {
                crate::services::discord::recovery_engine::producer_resume::schedule(
                    shared.clone(),
                    channel_id,
                );
            }
            if turn_evidence::o_owns(channel_id.get()) {
                continue;
            }
            if mailbox.is_err() || tick.is_unknown(channel_id) {
                continue;
            }
            if redrive_undelivered_backlog(registry, provider, shared.clone(), channel_id).await {
                applied += 1;
            }
        }

        let watcher_owner_channels: Vec<ChannelId> = shared
            .tmux_watchers
            .iter()
            .filter_map(|entry| {
                shared
                    .tmux_watchers
                    .owner_channel_for_tmux_session(entry.key())
            })
            .collect();
        for channel_id in watcher_owner_channels {
            if !redrive_channels.insert(channel_id) {
                continue;
            }
            #[cfg(unix)]
            if provider == &ProviderKind::Codex {
                crate::services::discord::recovery_engine::producer_resume::schedule(
                    shared.clone(),
                    channel_id,
                );
            }
            if turn_evidence::o_owns(channel_id.get()) {
                continue;
            }
            if redrive_undelivered_backlog(registry, provider, shared.clone(), channel_id).await {
                applied += 1;
            }
        }
    }
    applied
}
