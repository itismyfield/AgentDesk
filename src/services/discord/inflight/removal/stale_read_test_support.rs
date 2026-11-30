//! Shared inflight fixtures: stale rows with the tmux liveness override they serialize, session
//! rows, and the hooks production paths call.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind, upsert_hook_session_with_identity_pg,
};
use crate::db::dispatched_sessions::HookSessionUpsert;
use crate::db::dispatched_sessions::hosted_execution::test_support::TOKEN;
use crate::services::provider::ProviderKind;
use serde_json::Value;
use sqlx::PgPool;

use super::{INFLIGHT_MAX_AGE_SECS, InflightTurnState, inflight_state_path};

static TEST_TMUX_ALIVE_OVERRIDE: OnceLock<Mutex<Option<HashSet<String>>>> = OnceLock::new();

pub(super) fn set_test_tmux_alive_override(names: Option<&[&str]>) {
    let lock = TEST_TMUX_ALIVE_OVERRIDE.get_or_init(|| Mutex::new(None));
    let mut guard = lock.lock().expect("tmux alive override lock poisoned");
    *guard = names.map(|slice| slice.iter().map(|s| (*s).to_string()).collect());
}

pub(super) fn pane_alive_override(name: &str) -> Option<bool> {
    let guard = TEST_TMUX_ALIVE_OVERRIDE.get()?.lock().ok()?;
    guard.as_ref().map(|set| set.contains(name))
}

// Serialize fixtures that install the process-wide override.
pub(super) fn stale_override_test_mutex() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

pub(super) const G: u64 = 59_960;
pub(in crate::services::discord) const STALE: i64 = INFLIGHT_MAX_AGE_SECS as i64 + 1;
pub(in crate::services::discord) const CLAUDE: ProviderKind = ProviderKind::Claude;

/// Pinned generation, no live tmux pane, rows under `AGENTDESK_ROOT_DIR`.
pub(in crate::services::discord) struct Env {
    root: tempfile::TempDir,
    _root_env: crate::config::TestEnvVarGuard,
    _env_lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
    _tmux: std::sync::MutexGuard<'static, ()>,
}

impl Env {
    pub(in crate::services::discord) fn new() -> Self {
        let tmux = stale_override_test_mutex()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let root = tempfile::tempdir().unwrap();
        let _root_env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        adk_runtime::services::discord::runtime_store::set_process_generation_for_tests(Some(G));
        set_test_tmux_alive_override(Some(&[]));
        Self {
            root,
            _root_env,
            _env_lock: env_lock,
            _tmux: tmux,
        }
    }

    pub(in crate::services::discord) fn dir(&self) -> PathBuf {
        self.root.path().join("runtime").join("discord_inflight")
    }

    #[cfg(unix)]
    pub(in crate::services::discord) async fn with_root<T>(
        &self,
        root: &Path,
        run: impl std::future::Future<Output = T>,
    ) -> T {
        let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root,
        );
        run.await
    }

    /// Writes `state` verbatim into the Claude directory, `age` seconds old.
    pub(in crate::services::discord) fn seed(
        &self,
        state: &InflightTurnState,
        age: i64,
    ) -> PathBuf {
        let path = inflight_state_path(&self.dir(), &CLAUDE, state.channel_id);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        rewrite(&path, state, age);
        path
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        set_test_tmux_alive_override(None);
        adk_runtime::services::discord::runtime_store::set_process_generation_for_tests(None);
    }
}

pub(in crate::services::discord) fn row(channel_id: u64, tmux: Option<&str>) -> InflightTurnState {
    let (owner, msg, text) = (42, channel_id + 1, "prompt".to_string());
    let (tmux, out) = (tmux.map(str::to_string), Some("/tmp/out.jsonl".to_string()));
    let mut state = InflightTurnState::new(
        CLAUDE, channel_id, None, owner, msg, msg, text, None, tmux, out, None, 0,
    );
    state.born_generation = G - 1;
    state
}

pub(super) fn rewrite(path: &Path, state: &InflightTurnState, age: i64) {
    fs::write(path, serde_json::to_string_pretty(state).unwrap()).unwrap();
    let mtime = filetime::FileTime::from_unix_time(chrono::Utc::now().timestamp() - age, 0);
    filetime::set_file_mtime(path, mtime).unwrap();
}

pub(in crate::services::discord) fn snapshot(path: &Path) -> (Vec<u8>, std::time::SystemTime) {
    (
        fs::read(path).unwrap(),
        fs::metadata(path).unwrap().modified().unwrap(),
    )
}

/// The shapes the loader verdict retires: stale prior-generation, malformed,
/// and another provider's row filed in this directory.
pub(in crate::services::discord) fn seed_retirable(env: &Env) -> [PathBuf; 3] {
    let malformed = inflight_state_path(&env.dir(), &CLAUDE, 999);
    let mut foreign = row(5_996_003, None);
    foreign.provider = ProviderKind::Codex.as_str().to_string();
    let [stale, foreign] = [
        env.seed(&row(5_996_001, None), STALE),
        env.seed(&foreign, 0),
    ];
    fs::write(&malformed, "{ malformed json ]").unwrap();
    [stale, malformed, foreign]
}

#[cfg(unix)]
thread_local! {
    pub(super) static FIXED_NOW: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}
#[cfg(unix)]
pub(super) fn fixed_now() -> Option<&'static str> {
    FIXED_NOW.get()
}

#[cfg(unix)]
thread_local! {
    pub(super) static GUARD_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(unix)]
pub(super) fn note_guard_read() {
    GUARD_READS.set(GUARD_READS.get() + 1);
}

/// Barrier between the pinned reclaim's unlocked watcher-absence check and its locked downgrade.
pub(super) static AFTER_WATCHER_ABSENCE_CHECK: std::sync::Mutex<
    Option<(u64, Box<dyn FnOnce() + Send>)>,
> = std::sync::Mutex::new(None);

pub(super) fn after_watcher_absence_check(channel_id: u64) {
    let mut slot = AFTER_WATCHER_ABSENCE_CHECK.lock().unwrap();
    if slot.as_ref().is_some_and(|(id, _)| *id == channel_id)
        && let Some((_, hook)) = slot.take()
    {
        drop(slot);
        hook();
    }
}

/// Seeds the sessions row `claude/<token>/mac-mini:<name>` for `channel_id`;
/// `raw` is its hosted record, `None` for SQL NULL. Returns the row's key.
pub(in crate::services::discord) async fn seed_session_row(
    pool: &PgPool,
    name: &str,
    channel_id: u64,
    raw: Option<Value>,
) -> String {
    let key = format!("claude/{TOKEN}/mac-mini:{name}");
    seed_session_row_keyed(pool, &key, channel_id, raw).await;
    key
}

/// [`seed_session_row`] under a key the caller built.
pub(in crate::services::discord) async fn seed_session_row_keyed(
    pool: &PgPool,
    key: &str,
    channel_id: u64,
    raw: Option<Value>,
) {
    seed_session_row_hashed(pool, key, channel_id, TOKEN, raw).await;
}

/// [`seed_session_row_keyed`] with the channel identity of bot hash `hash`.
pub(in crate::services::discord) async fn seed_session_row_hashed(
    pool: &PgPool,
    key: &str,
    channel_id: u64,
    hash: &str,
    raw: Option<Value>,
) {
    let channel = channel_id.to_string();
    let params = HookSessionUpsert {
        session_key: key,
        instance_id: Some("test-node"),
        agent_id: None,
        provider: "claude",
        status: "idle",
        session_info: None,
        model: None,
        tokens: None,
        cwd: None,
        active_dispatch_id: None,
        thread_channel_id: None,
        channel_id: Some(&channel),
        claude_session_id: None,
        raw_provider_session_id: None,
        turn_start_nonce: None,
        dispatched_origin: false,
    };
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: hash,
        channel_id: &channel,
    };
    upsert_hook_session_with_identity_pg(pool, params, Some(identity))
        .await
        .unwrap();
    sqlx::query("UPDATE sessions SET hosted_execution = $2 WHERE session_key = $1")
        .bind(key)
        .bind(raw)
        .execute(pool)
        .await
        .unwrap();
}
