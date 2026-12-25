//! The canary keeps its queued input while nothing could run it in the configured workspace.

use std::path::PathBuf;

use notify::{RecursiveMode, Watcher};
use tokio::sync::Notify;

use super::super::*;
use crate::services::codex_tui::canary::CANARY_CHANNEL;
use crate::services::discord::queue_io::QueueReleaseWatch;

/// Without a core session intake can only auto-start, and an unusable workspace would consume the
/// input with an error reply. Not cached, so a config reload is picked up on the next kick.
pub async fn parked(shared: &Arc<SharedData>, provider: &ProviderKind, channel: ChannelId) -> bool {
    if !matches!(provider, ProviderKind::Codex) || channel.get() != CANARY_CHANNEL {
        return false;
    }
    let release = QueueReleaseWatch::observe(shared, provider, channel);
    let core = shared.core.lock().await;
    let workspace =
        crate::services::discord::settings::resolve_workspace(channel, None).map(PathBuf::from);
    if core.sessions.contains_key(&channel) || workspace.as_ref().is_some_and(|at| at.is_dir()) {
        return false;
    }
    let attached = core.canary_recheck.clone();
    release.arm_until(
        async move {
            tokio::select! {
                () = attached.notified() => {}
                () = directory_ready(workspace) => {}
            }
        },
        "canary_workspace_ready",
    );
    true
}

async fn directory_ready(path: Option<PathBuf>) {
    let nearest = || path.as_deref()?.ancestors().find(|at| at.is_dir());
    while let Some(parent) = nearest() {
        if path.as_deref() == Some(parent) {
            return;
        }
        let changed = Arc::new(Notify::new());
        let seen = changed.clone();
        let watch =
            notify::recommended_watcher(move |_| seen.notify_one()).and_then(|mut watch| {
                watch.watch(parent, RecursiveMode::NonRecursive)?;
                Ok(watch)
            });
        if let Err(error) = &watch {
            tracing::warn!(%error, "canary workspace cannot be watched");
            break;
        }
        while nearest() == Some(parent) {
            changed.notified().await;
        }
    }
    std::future::pending().await
}
