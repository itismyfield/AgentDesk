use super::*;
#[cfg(unix)]
use std::sync::{
    Arc, Mutex, OnceLock, Weak,
    atomic::{AtomicBool, Ordering},
};

#[cfg(unix)]
struct Observed {
    path: std::path::PathBuf,
    pin: InflightEpisodePin,
    key: serde_json::Value,
    removed: AtomicBool,
    ready: tokio::sync::Notify,
}
#[cfg(unix)]
fn watches() -> &'static Mutex<Vec<Weak<Observed>>> {
    static WATCHES: OnceLock<Mutex<Vec<Weak<Observed>>>> = OnceLock::new();
    WATCHES.get_or_init(Default::default)
}
#[cfg(unix)]
pub struct Watch(Arc<Observed>);
#[cfg(unix)]
impl Watch {
    pub fn key(&self) -> serde_json::Value {
        self.0.key.clone()
    }
    pub async fn removed(self) {
        let ready = self.0.ready.notified();
        tokio::pin!(ready);
        ready.as_mut().enable();
        if !self.0.removed.load(Ordering::Acquire) {
            ready.await;
        }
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
        path,
        pin: InflightEpisodePin::from_state(&row),
        key: serde_json::json!({"provider":row.provider,"channel":row.channel_id,"owner":row.request_owner_user_id,"anchor":row.user_msg_id,"nonce":row.turn_nonce,"generation":row.born_generation,"started_at":row.started_at}),
        removed: AtomicBool::new(false),
        ready: tokio::sync::Notify::new(),
    });
    let mut watches = watches().lock().unwrap_or_else(|e| e.into_inner());
    watches.retain(|w| w.strong_count() > 0);
    watches.push(Arc::downgrade(&observed));
    Ok(Some(Watch(observed)))
}

#[cfg(unix)]
type ChannelWaits = dashmap::DashMap<std::path::PathBuf, tokio::sync::oneshot::Sender<()>>;
#[cfg(unix)]
static CHANNEL_WAITS: std::sync::LazyLock<ChannelWaits> =
    std::sync::LazyLock::new(Default::default);

/// One scheduling waiter per row path. Recheck the hold while registering so a concurrent unlink
/// either signals the waiter or is already visible. A new judgement supersedes the old waiter.
#[cfg(unix)]
pub fn when_channel_row_clears(
    provider: &ProviderKind,
    channel: u64,
    held: impl FnOnce() -> bool,
) -> Option<tokio::sync::oneshot::Receiver<()>> {
    let path = inflight_state_path(&inflight_runtime_root()?, provider, channel);
    let entry = CHANNEL_WAITS.entry(path);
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
#[cfg(unix)]
pub(super) fn removed(path: &Path, pin: Option<InflightEpisodePin>) {
    if let Some((_, tx)) = CHANNEL_WAITS.remove(path) {
        let _ = tx.send(());
    }
    let Some(pin) = pin else { return };
    let mut watches = watches().lock().unwrap_or_else(|e| e.into_inner());
    watches.retain(|weak| {
        let Some(watch) = weak.upgrade() else {
            return false;
        };
        if watch.path == path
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
    #[cfg(not(unix))]
    let _ = path;
    remove()?;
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
