//! The canary keeps its queued input while nothing could run it in the configured workspace.

use super::super::*;
use crate::services::codex_tui::canary::CANARY_CHANNEL;

/// Without a core session intake can only auto-start, and an unusable workspace would consume the
/// input with an error reply. Not cached, so a config reload is picked up on the next kick.
pub async fn parked(shared: &Arc<SharedData>, provider: &ProviderKind, channel: ChannelId) -> bool {
    if !matches!(provider, ProviderKind::Codex) || channel.get() != CANARY_CHANNEL {
        return false;
    }
    let mut core = shared.core.lock().await;
    let held = unavailable(&core, channel);
    let newly_held = held && !core.canary_waiting;
    core.canary_waiting = held;
    if newly_held {
        core.canary_recheck.notify_one();
    }
    held
}

fn unavailable(
    core: &crate::services::discord::health::state::session::CoreState,
    channel: ChannelId,
) -> bool {
    !core.sessions.contains_key(&channel)
        && crate::services::discord::settings::resolve_workspace(channel, None)
            .is_none_or(|workspace| !std::path::Path::new(&workspace).is_dir())
}

pub async fn wait_for_eligibility(shared: Arc<SharedData>) {
    let channel = ChannelId::new(CANARY_CHANNEL);
    let provider = ProviderKind::Codex;
    let mut updates = crate::config_live_reload::subscribe();
    let recheck = shared.core.lock().await.canary_recheck.clone();
    loop {
        let _workspace = shared.core.lock().await.canary_waiting.then(|| {
            let workspace = crate::services::discord::settings::resolve_workspace(channel, None)?;
            super::super::queue_io::path_watch::watch_path(workspace.as_ref(), recheck.clone())
        });
        let released = {
            let mut core = shared.core.lock().await;
            let released = core.canary_waiting && !unavailable(&core, channel);
            if released {
                core.canary_waiting = false;
            }
            released
        };
        if released {
            super::super::queue_io::schedule_deferred_idle_queue_kickoff_immediate(
                shared.clone(),
                provider.clone(),
                channel,
                "canary_workspace_ready",
            );
        }
        tokio::select! {
            changed = updates.changed() => if changed.is_err() { return; },
            () = recheck.notified() => {},
        }
    }
}
