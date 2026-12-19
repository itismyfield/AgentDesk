use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, LockResult, Mutex, MutexGuard, Weak};

static TMUX_SOURCE_AUTHORITY_LOCKS: LazyLock<Mutex<HashMap<String, Weak<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static SOURCE_AUTHORITY_CONTENTION_ARMED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub static SOURCE_AUTHORITY_CONTENDED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
struct SourceAuthorityContention(String);

#[cfg(any(test, feature = "test-support"))]
pub fn source_authority_contention_key_for_tests(operation: impl FnOnce()) -> Option<String> {
    let previous = SOURCE_AUTHORITY_CONTENTION_ARMED.replace(true);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(operation));
    SOURCE_AUTHORITY_CONTENTION_ARMED.set(previous);
    match result.err()?.downcast::<SourceAuthorityContention>() {
        Ok(contention) => Some(contention.0),
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

pub struct TmuxSourceAuthority<'a>(&'a str, &'a str);

impl<'a> TmuxSourceAuthority<'a> {
    pub fn session(&self) -> &'a str {
        self.0
    }

    pub fn invalidate(&self) {
        invalidate_session_temp_source(self.1);
    }

    pub fn revision(&self) -> Option<u64> {
        crate::services::cluster::stream_relay::source_read_proof::revision(self.1)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn pin(
        &self,
    ) -> Option<crate::services::cluster::stream_relay::source_read_proof::SourcePin> {
        crate::services::cluster::stream_relay::source_read_proof::SourcePin::capture(
            self.1.to_owned(),
        )
    }
}

pub fn invalidate_session_temp_source(stem: &str) {
    crate::services::cluster::stream_relay::source_read_proof::invalidate_source(stem);
}

fn source_authority_lock_for_key(key: &str) -> Arc<Mutex<()>> {
    let mut locks = TMUX_SOURCE_AUTHORITY_LOCKS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if let Some(lock) = locks.get(key).and_then(Weak::upgrade) {
        return lock;
    }
    locks.retain(|_, lock| lock.strong_count() != 0);
    let lock = Arc::new(Mutex::new(()));
    locks.insert(key.to_string(), Arc::downgrade(&lock));
    lock
}

fn source_authority_probe() -> Option<fn(&str)> {
    #[cfg(any(test, feature = "test-support"))]
    if SOURCE_AUTHORITY_CONTENTION_ARMED.get()
        || SOURCE_AUTHORITY_CONTENDED.with_borrow(Option::is_some)
    {
        return Some(|key| {
            if let Some(contended) = SOURCE_AUTHORITY_CONTENDED.take() {
                contended();
            }
            if SOURCE_AUTHORITY_CONTENTION_ARMED.replace(false) {
                std::panic::resume_unwind(Box::new(SourceAuthorityContention(key.to_string())));
            }
        });
    }
    None
}

fn lock_source_authority<'a>(
    lock: &'a Mutex<()>,
    key: &str,
    probe: Option<fn(&str)>,
) -> LockResult<MutexGuard<'a, ()>> {
    if let Some(contended) = probe {
        match lock.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(std::sync::TryLockError::Poisoned(poison)) => return Err(poison),
            Err(std::sync::TryLockError::WouldBlock) => contended(key),
        }
    }
    lock.lock()
}

fn with_source_authority_key<R>(key: &str, operation: impl FnOnce() -> R) -> R {
    let lock = source_authority_lock_for_key(key);
    let _guard = lock_source_authority(&lock, key, source_authority_probe())
        .unwrap_or_else(|poison| poison.into_inner());
    operation()
}

pub fn with_session_temp_source_authority<R>(
    session_temp_stem: &str,
    operation: impl FnOnce() -> R,
) -> R {
    with_source_authority_key(session_temp_stem, operation)
}

pub fn with_tmux_source_authority<R>(
    tmux_session_name: &str,
    operation: impl FnOnce(&TmuxSourceAuthority<'_>) -> R,
) -> R {
    let key = session_temp_prefix(tmux_session_name.trim());
    with_source_authority_key(&key, || {
        operation(&TmuxSourceAuthority(tmux_session_name.trim(), &key))
    })
}

pub fn try_with_tmux_source_authority<R>(
    tmux_session_name: &str,
    operation: impl FnOnce(&TmuxSourceAuthority<'_>) -> R,
) -> Option<R> {
    let key = session_temp_prefix(tmux_session_name.trim());
    let lock = source_authority_lock_for_key(&key);
    let _guard = match lock.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(poison)) => poison.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return None,
    };
    Some(operation(&TmuxSourceAuthority(
        tmux_session_name.trim(),
        &key,
    )))
}

const SESSIONS_SUBDIR: &str = "runtime/sessions";

pub const CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT: &str = "codex-tui-rollout.json";

pub fn persistent_sessions_dir() -> Option<PathBuf> {
    crate::config::runtime_root().map(|root| root.join(SESSIONS_SUBDIR))
}

pub fn agentdesk_temp_dir() -> String {
    match persistent_sessions_dir() {
        Some(dir) => {
            let _ = ensure_sessions_dir_once(&dir);
            dir.display().to_string()
        }
        None => std::env::temp_dir().display().to_string(),
    }
}

static ENSURED_SESSIONS_DIRS: LazyLock<Mutex<HashSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

fn ensure_sessions_dir_once(dir: &PathBuf) -> std::io::Result<()> {
    let mut ensured = ENSURED_SESSIONS_DIRS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if !ensured.contains(dir) {
        ensure_sessions_dir_inner(dir)?;
        ensured.insert(dir.clone());
    }
    Ok(())
}

fn ensure_sessions_dir_inner(dir: &PathBuf) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(dir)?.permissions();
        if perms.mode() & 0o777 != 0o700 {
            perms.set_mode(0o700);
            std::fs::set_permissions(dir, perms)?;
        }
    }
    Ok(())
}

pub fn ensure_sessions_dir_on_startup() -> Result<(), String> {
    let Some(dir) = persistent_sessions_dir() else {
        return Ok(());
    };
    ensure_sessions_dir_once(&dir)
        .map_err(|e| format!("Failed to create sessions dir '{}': {}", dir.display(), e))
}

fn host_temp_namespace() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "unknown-host".to_string())
}

pub(crate) fn session_temp_prefix(session_name: &str) -> String {
    let host = host_temp_namespace();
    let mut hasher = Sha256::new();
    hasher.update(current_tmux_owner_marker().as_bytes());
    hasher.update(b"|");
    hasher.update(host.as_bytes());
    let digest = hasher.finalize();
    let runtime_hash = format!("{:x}", digest);
    format!(
        "agentdesk-{}-{}-{}",
        &runtime_hash[..12],
        host,
        session_name
    )
}

pub fn session_temp_path(session_name: &str, extension: &str) -> String {
    format!(
        "{}/{}.{}",
        agentdesk_temp_dir(),
        session_temp_prefix(session_name),
        extension
    )
}

pub fn session_temp_path_read_only(session_name: &str, extension: &str) -> String {
    persistent_sessions_dir().map_or_else(
        || legacy_tmp_session_path(session_name, extension),
        |dir| {
            dir.join(format!(
                "{}.{}",
                session_temp_prefix(session_name),
                extension
            ))
            .display()
            .to_string()
        },
    )
}

pub fn legacy_tmp_session_path(session_name: &str, extension: &str) -> String {
    format!(
        "{}/{}.{}",
        std::env::temp_dir().display(),
        session_temp_prefix(session_name),
        extension
    )
}

pub fn resolve_session_temp_path(session_name: &str, extension: &str) -> Option<String> {
    let new_path = session_temp_path_read_only(session_name, extension);
    if std::path::Path::new(&new_path).exists() {
        return Some(new_path);
    }
    let legacy = legacy_tmp_session_path(session_name, extension);
    if std::path::Path::new(&legacy).exists() {
        return Some(legacy);
    }
    None
}

pub fn current_tmux_owner_marker() -> String {
    crate::config::runtime_root()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| ".adk/release".to_string())
}
