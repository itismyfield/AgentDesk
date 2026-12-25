use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use notify::{PollWatcher, RecursiveMode, Watcher};
use tokio::sync::Notify;

const SCAN_INTERVAL: Duration = Duration::from_millis(500);

pub async fn path_changed(path: Option<PathBuf>) {
    let changed = Arc::new(Notify::new());
    let _watch = path.and_then(|path| watch_path(&path, changed.clone()));
    changed.notified().await;
}

pub fn watch_path(path: &Path, changed: Arc<Notify>) -> Option<PollWatcher> {
    let existing = path.ancestors().find(|at| at.is_dir())?;
    let mut watcher = PollWatcher::new(
        move |event: notify::Result<notify::Event>| {
            if event.is_ok() {
                changed.notify_one();
            }
        },
        notify::Config::default().with_poll_interval(SCAN_INTERVAL),
    )
    .ok()?;
    watcher.watch(existing, RecursiveMode::NonRecursive).ok()?;
    Some(watcher)
}
