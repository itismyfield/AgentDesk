//! The canary keeps its queued input while nothing could run it in the configured workspace.

use super::super::*;
use crate::services::codex_tui::canary::CANARY_CHANNEL;

/// Without a core session intake can only auto-start, and an unusable workspace would consume the
/// input with an error reply. Not cached, so a config reload is picked up on the next kick.
pub async fn parked(shared: &Arc<SharedData>, provider: &ProviderKind, channel: ChannelId) -> bool {
    if !matches!(provider, ProviderKind::Codex) || channel.get() != CANARY_CHANNEL {
        return false;
    }
    !shared.core.lock().await.sessions.contains_key(&channel)
        && crate::services::discord::settings::resolve_workspace(channel, None)
            .is_none_or(|workspace| !std::path::Path::new(&workspace).is_dir())
}

fn workspace_changed(shared: Arc<SharedData>, channel: ChannelId) {
    if channel.get() == CANARY_CHANNEL && shared.mailbox_peek(channel).is_some() {
        schedule_deferred_idle_queue_kickoff_immediate(
            shared,
            ProviderKind::Codex,
            channel,
            "canary_workspace_changed",
        );
    }
}

pub async fn watch_settings(shared: &Arc<SharedData>) {
    if shared.provider != ProviderKind::Codex {
        return;
    }
    let mut settings = crate::config_live_reload::subscribe();
    let weak = Arc::downgrade(shared);
    let owner = weak.clone();
    shared
        .core
        .lock()
        .await
        .on_session_attached(move |channel| {
            if let Some(shared) = owner.upgrade() {
                workspace_changed(shared, channel);
            }
        });
    let channel = ChannelId::new(CANARY_CHANNEL);
    super::super::task_supervisor::spawn_observed("canary_workspace_settings", async move {
        while settings.changed().await.is_ok() {
            let Some(shared) = weak.upgrade() else { break };
            workspace_changed(shared, channel);
        }
    });
}
