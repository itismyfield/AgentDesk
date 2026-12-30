use std::path::PathBuf;

use notify::{RecursiveMode, Watcher};
use tokio::sync::watch;

use super::super::*;
use crate::services::chat::queue::QueueReleaseWatch;
use crate::services::codex_tui::canary::CANARY_CHANNEL;

pub async fn parked(shared: &Arc<SharedData>, provider: &ProviderKind, channel: ChannelId) -> bool {
    if !matches!(provider, ProviderKind::Codex) || channel.get() != CANARY_CHANNEL {
        return false;
    }
    let release = QueueReleaseWatch::observe(shared, provider, channel);
    let core = shared.core.lock().await;
    let workspace =
        crate::services::chat::settings::resolve_workspace(channel, None).map(PathBuf::from);
    if core.sessions.contains_key(&channel) || workspace.as_ref().is_some_and(|at| at.is_dir()) {
        return false;
    }
    release.arm_until(directory_ready(workspace), "canary_workspace_ready");
    true
}

async fn directory_ready(path: Option<PathBuf>) {
    let nearest = || path.as_deref()?.ancestors().find(|at| at.is_dir());
    while let Some(parent) = nearest() {
        if path.as_deref() == Some(parent) {
            return;
        }
        let (tx, mut changed) = watch::channel(true);
        let watch = watch_directory(parent, tx);
        if let Err(error) = &watch {
            tracing::warn!(%error, "canary workspace cannot be watched");
            break;
        }
        while nearest() == Some(parent) {
            if changed.changed().await.is_err() || !*changed.borrow_and_update() {
                break;
            }
        }
    }
    std::future::pending().await
}

pub(crate) fn watch_directory(
    target: &std::path::Path,
    changed: watch::Sender<bool>,
) -> notify::Result<(notify::RecommendedWatcher, PathBuf)> {
    let parent = target.ancestors().find(|at| at.is_dir()).unwrap_or(target);
    let directory = parent.to_owned();
    let missing = (parent != target).then(|| target.to_owned());
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        use notify::EventKind;
        use notify::event::{AccessKind::Close, AccessMode::Write};
        if matches!(&event, Ok(e) if matches!(e.kind, EventKind::Access(kind) if kind!=Close(Write)))
        {
            return;
        }
        if let (Some(target), Ok(e)) = (&missing, &event)
            && !e.need_rescan()
            && !e.paths.iter().any(|path| target.starts_with(path))
        {
            return;
        }
        let valid = event.is_ok_and(|e| {
            !e.need_rescan() && !(e.paths.contains(&directory) && !directory.is_dir())
        });
        changed.send_if_modified(|open| *open && std::mem::replace(open, valid));
    })?;
    watcher.watch(parent, RecursiveMode::NonRecursive)?;
    Ok((watcher, parent.to_owned()))
}
