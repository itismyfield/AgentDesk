use super::*;
#[cfg(unix)]
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, Ordering},
};
use std::{path::PathBuf, sync::LazyLock};

#[cfg(unix)]
struct Observed {
    path: PathBuf,
    pin: InflightEpisodePin,
    key: serde_json::Value,
    removed: AtomicBool,
    ready: tokio::sync::Notify,
}
#[cfg(unix)]
static WATCHES: Mutex<Vec<Weak<Observed>>> = Mutex::new(Vec::new());
fn normalized_key(path: &Path) -> PathBuf {
    path.parent()
        .zip(path.file_name())
        .and_then(|(dir, name)| fs::canonicalize(dir).ok().map(|dir| dir.join(name)))
        .unwrap_or_else(|| path.to_path_buf())
}
#[cfg(unix)]
pub struct Watch(Arc<Observed>);
#[cfg(unix)]
impl Watch {
    pub fn key(&self) -> serde_json::Value {
        self.0.key.clone()
    }
    pub async fn removed(self) {
        self.0.ready.notified().await;
    }
}
// Registration and capture share the existing row lock, so a deletion cannot slip between them.
#[cfg(unix)]
pub fn watch(provider: &ProviderKind, channel: u64) -> Result<Option<Watch>, String> {
    let root = inflight_runtime_root().ok_or("inflight root unavailable")?;
    let path = inflight_state_path(&root, provider, channel);
    let _lock = lock_inflight_state_path(&path)?;
    let bytes = match fs::read_to_string(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let row = parse_inflight_state_content(&bytes).map_err(|e| e.to_string())?;
    let observed = Arc::new(Observed {
        path: normalized_key(&path),
        pin: InflightEpisodePin::from_state(&row),
        key: serde_json::json!({"provider":row.provider,"channel":row.channel_id,"owner":row.request_owner_user_id,"anchor":row.user_msg_id,"nonce":row.turn_nonce,"generation":row.born_generation,"started_at":row.started_at}),
        removed: AtomicBool::new(false),
        ready: tokio::sync::Notify::new(),
    });
    let mut watches = WATCHES.lock().unwrap_or_else(|e| e.into_inner());
    watches.retain(|w| w.strong_count() > 0);
    watches.push(Arc::downgrade(&observed));
    Ok(Some(Watch(observed)))
}

type ChannelWaits = dashmap::DashMap<(PathBuf, bool), tokio::sync::oneshot::Sender<()>>;
static CHANNEL_WAITS: LazyLock<ChannelWaits> = LazyLock::new(Default::default);

/// One scheduling waiter per row path. Recheck the hold while registering so a concurrent unlink
/// either signals the waiter or is already visible. A new judgement supersedes the old waiter.
#[cfg(unix)]
pub fn when_channel_row_clears(
    provider: &ProviderKind,
    channel: u64,
    held: impl FnOnce() -> bool,
) -> Option<tokio::sync::oneshot::Receiver<()>> {
    when_removed(provider, channel, false, held)
}

pub(in crate::services::discord) fn when_removed(
    provider: &ProviderKind,
    channel: u64,
    cancelled: bool,
    held: impl FnOnce() -> bool,
) -> Option<tokio::sync::oneshot::Receiver<()>> {
    let path = inflight_state_path(&inflight_runtime_root()?, provider, channel);
    let entry = CHANNEL_WAITS.entry((normalized_key(&path), cancelled));
    let (tx, rx) = tokio::sync::oneshot::channel();
    if held() {
        entry.insert(tx);
    } else {
        if let dashmap::mapref::entry::Entry::Occupied(previous) = entry {
            previous.remove();
        }
        let _ = tx.send(());
    }
    Some(rx)
}

// An exact-episode cleanup still needs its identity, even when a channel-level recheck is due.
#[cfg(unix)]
pub(super) fn capture(path: &Path) -> Option<InflightEpisodePin> {
    let bytes = fs::read_to_string(path).ok()?;
    let row = parse_inflight_state_content(&bytes).ok()?;
    Some(InflightEpisodePin::from_state(&row))
}
fn notify_channel(key: &Path) {
    for cancelled in [false, true] {
        if let Some((_, tx)) = CHANNEL_WAITS.remove(&(key.to_owned(), cancelled)) {
            let _ = tx.send(());
        }
    }
}
#[cfg(unix)]
pub(super) fn removed(path: &Path, pin: Option<InflightEpisodePin>) {
    let key = normalized_key(path);
    notify_channel(&key);
    let Some(pin) = pin else { return };
    let mut watches = WATCHES.lock().unwrap_or_else(|e| e.into_inner());
    watches.retain(|weak| {
        let Some(watch) = weak.upgrade() else {
            return false;
        };
        if watch.path == key
            && watch.pin.is_same_episode_as(&pin)
            && !watch.removed.swap(true, Ordering::AcqRel)
        {
            watch.ready.notify_one();
        }
        true
    });
}
pub(super) fn unlink(
    path: &Path,
    remove: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    #[cfg(unix)]
    let pin = capture(path);
    remove()?;
    #[cfg(not(unix))]
    notify_channel(&normalized_key(path));
    #[cfg(unix)]
    {
        sync_removed(path);
        removed(path, pin);
    }
    Ok(())
}

#[cfg(all(test, unix))]
#[path = "row_removed_tests.rs"]
mod tests;

#[cfg(all(unix, test))]
mod symlink_tests {
    use super::*;

    #[tokio::test]
    async fn canonical_removal_wakes_waiters_registered_through_a_symlink() {
        let fixture = tempfile::tempdir().unwrap();
        let real = fixture.path().join("real");
        let alias = fixture.path().join("alias");
        fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(&alias);
        let provider = ProviderKind::Claude;
        for (channel, notify_alias) in [(7_787_993, false), (7_787_994, true)] {
            let path = inflight_state_path(&inflight_runtime_root().unwrap(), &provider, channel);
            let mut row = InflightTurnState::new(
                provider.clone(),
                channel,
                Some("fixture".into()),
                7,
                8,
                9,
                "body".into(),
                None,
                None,
                None,
                None,
                0,
            );
            row.turn_nonce = Some("fixture-episode".into());
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, serde_json::to_vec(&row).unwrap()).unwrap();
            assert!(path.starts_with(&alias));
            let canonical = path.canonicalize().unwrap();
            assert_ne!(canonical, path);
            let observed = watch(&provider, channel).unwrap().unwrap();
            let mut wake = when_channel_row_clears(&provider, channel, || path.is_file()).unwrap();
            assert!(matches!(
                wake.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ));

            let pin = capture(&canonical).unwrap();
            fs::rename(&canonical, canonical.with_extension("retired")).unwrap();
            assert!(!canonical.exists());
            let notified_path = if notify_alias { &path } else { &canonical };
            removed(notified_path, Some(pin));
            assert!(wake.try_recv().is_ok());
            assert!(observed.0.removed.load(Ordering::Acquire));
            observed.removed().await;
        }
    }
}
