use super::*;
#[cfg(unix)]
use std::{ffi::OsString, os::unix::fs::MetadataExt};
#[cfg(unix)]
use std::sync::{
    Arc, Mutex, OnceLock, Weak,
    atomic::{AtomicBool, Ordering},
};

#[cfg(unix)]
struct Observed {
    key: RowKey,
    pin: InflightEpisodePin,
    identity: serde_json::Value,
    removed: AtomicBool,
    ready: tokio::sync::Notify,
}
#[cfg(unix)]
fn watches() -> &'static Mutex<Vec<Weak<Observed>>> {
    static WATCHES: OnceLock<Mutex<Vec<Weak<Observed>>>> = OnceLock::new();
    WATCHES.get_or_init(Default::default)
}
#[cfg(unix)]
type RowKey = (u64, u64, OsString);

#[cfg(unix)]
fn row_key(path: &Path) -> Option<RowKey> {
    let dir = fs::metadata(path.parent()?).ok()?;
    Some((dir.dev(), dir.ino(), path.file_name()?.to_owned()))
}
#[cfg(unix)]
pub struct Watch(Arc<Observed>);
#[cfg(unix)]
impl Watch {
    pub fn key(&self) -> serde_json::Value {
        self.0.identity.clone()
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
        key: row_key(&path).ok_or("inflight row directory unavailable")?,
        pin: InflightEpisodePin::from_state(&row),
        identity: serde_json::json!({"provider":row.provider,"channel":row.channel_id,"owner":row.request_owner_user_id,"anchor":row.user_msg_id,"nonce":row.turn_nonce,"generation":row.born_generation,"started_at":row.started_at}),
        removed: AtomicBool::new(false),
        ready: tokio::sync::Notify::new(),
    });
    let mut watches = watches().lock().unwrap_or_else(|e| e.into_inner());
    watches.retain(|w| w.strong_count() > 0);
    watches.push(Arc::downgrade(&observed));
    Ok(Some(Watch(observed)))
}

#[cfg(unix)]
type ChannelWaits = dashmap::DashMap<RowKey, tokio::sync::oneshot::Sender<()>>;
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
    let (tx, rx) = tokio::sync::oneshot::channel();
    let Some(key) = row_key(&path) else {
        if held() {
            return None;
        }
        let _ = tx.send(());
        return Some(rx);
    };
    let entry = CHANNEL_WAITS.entry(key);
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

#[cfg(unix)]
pub(in crate::services::discord) fn removed(path: &Path, pin: Option<InflightEpisodePin>) {
    let Some(key) = row_key(path) else { return };
    if let Some((_, tx)) = CHANNEL_WAITS.remove(&key) {
        let _ = tx.send(());
    }
    let Some(pin) = pin else { return };
    let mut watches = watches().lock().unwrap_or_else(|e| e.into_inner());
    watches.retain(|weak| {
        let Some(watch) = weak.upgrade() else {
            return false;
        };
        if watch.key == key
            && watch.pin.is_same_episode_as(&pin)
            && !watch.removed.swap(true, Ordering::AcqRel)
        {
            watch.ready.notify_one();
        }
        true
    });
}
#[cfg(unix)]
pub(in crate::services::discord) fn projection_token(row: &InflightTurnState) -> Option<&str> {
    let (token, locator) = row
        .session_key
        .as_deref()?
        .strip_prefix("claude/")?
        .split_once('/')?;
    (!token.is_empty() && !locator.is_empty()).then_some(token)
}

#[cfg(unix)]
pub(super) fn claims_native_projection(
    path: &Path,
    row: &InflightTurnState,
) -> std::io::Result<bool> {
    let Some(nonce) = row.turn_nonce.as_deref().filter(|value| !value.is_empty()) else {
        return Ok(false);
    };
    let anchor = row.effective_finalizer_turn_id();
    if row.provider != "claude" || row.born_generation == 0 || anchor == 0 {
        return Ok(false);
    }
    let Some(token) = projection_token(row) else {
        return Ok(false);
    };
    let runtime = path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .ok_or_else(|| std::io::Error::other("inflight runtime unavailable"))?
        .canonicalize()?;
    crate::services::turn_orchestrator::native_settlement::boot::claims_projection(
        &runtime,
        token,
        row.channel_id,
        (anchor, row.born_generation, nonce),
        row.hosted_execution_nonce.as_deref(),
    )
    .map_err(|error| std::io::Error::other(format!("{error:?}")))
}

pub(super) fn unlink(
    path: &Path,
    remove: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    #[cfg(unix)]
    let pin = {
        let row = fs::read_to_string(path)
            .ok()
            .and_then(|bytes| parse_inflight_state_content(&bytes).ok());
        if let Some(row) = row.as_ref()
            && claims_native_projection(path, row)?
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "native owner holds this projection",
            ));
        }
        row.as_ref().map(InflightEpisodePin::from_state)
    };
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
