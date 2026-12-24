//! `storage.worktree_orphan_sweep`: hourly cleanup of orphaned git worktrees under
//! `~/.adk/release/worktrees/`.
//!
//! - Managed root (`worktrees/<repo>/`): unowned dispatch/automation worktrees older
//!   than [`MANAGED_FRESH_PROVISION_MIN_AGE`] go through
//!   [`crate::services::git::cleanup_managed_worktree`], which keeps dirty or unmerged trees.
//! - `release-*` names are never swept ([`PROTECTED_INFRA_NAME_PREFIXES`]).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

mod live_owners;

use anyhow::Result;
use sqlx::PgPool;

use crate::services::git::worktree_cleanup::{
    Preservation, PreservedCounts, Removal, RemovalResult, cleanup, log_preserved, record_preserved,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SweepReport {
    pub scanned_dirs: u64,
    pub active_cwd_count: u64,
    pub orphan_count: u64,
    pub removed_dirs: u64,
    pub errors: u64,
    /// Worktrees scanned by the managed-root pass; its removals go to `managed_removed`.
    pub managed_scanned: u64,
    pub managed_removed: u64,
    /// Unowned flat-root dirs kept because their name is not runtime-created.
    pub protected_unmatched: u64,
    /// Unowned managed worktrees kept because they are younger than
    /// [`MANAGED_FRESH_PROVISION_MIN_AGE`].
    pub protected_fresh: u64,
    pub preserved: PreservedCounts,
}

pub async fn run(pool: PgPool) -> Result<()> {
    let worktrees_root = crate::config::runtime_root()
        .map(|root| root.join("worktrees"))
        .unwrap_or_else(|| PathBuf::from("worktrees"));
    let report = run_inner(&worktrees_root, &pool).await?;
    tracing::info!(
        target: "maintenance",
        job = "storage.worktree_orphan_sweep",
        worktrees_root = %worktrees_root.display(),
        scanned = report.scanned_dirs,
        active_cwds = report.active_cwd_count,
        orphans = report.orphan_count,
        removed = report.removed_dirs,
        errors = report.errors,
        managed_scanned = report.managed_scanned,
        managed_removed = report.managed_removed,
        protected_unmatched = report.protected_unmatched,
        protected_fresh = report.protected_fresh,
        preserved = ?report.preserved,
        "worktree_orphan_sweep completed"
    );
    Ok(())
}

async fn run_blocking_filesystem<T, F>(operation: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        #[cfg(any(test, feature = "test-support"))]
        observe_blocking_call_site();
        operation()
    })
    .await
    .map_err(|error| anyhow::anyhow!("worktree filesystem task failed: {error}"))
}

fn child_directories(root: &Path) -> impl Iterator<Item = PathBuf> {
    let entries = std::fs::read_dir(root).into_iter().flatten().flatten();
    entries
        .filter(|entry| entry.metadata().is_ok_and(|metadata| metadata.is_dir()))
        .map(|entry| entry.path())
}

#[cfg(any(test, feature = "test-support"))]
static BLOCKING_CALL_SITE_OBSERVER: std::sync::Mutex<
    Option<std::sync::mpsc::Sender<std::thread::ThreadId>>,
> = std::sync::Mutex::new(None);

#[cfg(any(test, feature = "test-support"))]
fn observe_blocking_call_site() {
    if let Some(observer) = BLOCKING_CALL_SITE_OBSERVER
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
    {
        let _ = observer.send(std::thread::current().id());
    }
}

async fn collect_child_directories_off_runtime(root: PathBuf) -> Result<Vec<PathBuf>> {
    run_blocking_filesystem(move || child_directories(&root).collect()).await
}

async fn run_inner(worktrees_root: &Path, pool: &PgPool) -> Result<SweepReport> {
    let mut report = SweepReport::default();

    let root = worktrees_root.to_path_buf();
    if !run_blocking_filesystem(move || root.exists()).await? {
        return Ok(report);
    }

    // A failed keep-set query must skip all deletions: an empty fallback set would make
    // every live worktree look unowned.
    let active_cwds = match fetch_resumable_cwds(pool).await {
        Ok(set) => set,
        Err(error) => {
            tracing::warn!(
                target: "maintenance",
                job = "storage.worktree_orphan_sweep",
                error = %error,
                "resumable-session keep-set query failed; cannot prove no live owner — skipping all deletions this run (fail-closed)"
            );
            return Ok(report);
        }
    };
    report.active_cwd_count = active_cwds.len() as u64;

    let live_paths = collect_live_host_paths(Some(pool)).await?;
    sweep_with_owners(worktrees_root, report, &active_cwds, live_paths).await
}

async fn sweep_with_owners(
    worktrees_root: &Path,
    mut report: SweepReport,
    active_cwds: &HashSet<String>,
    live_paths: Option<HashSet<String>>,
) -> Result<SweepReport> {
    let Some(live_host_paths) = live_paths else {
        tracing::warn!(
            target: "maintenance",
            job = "storage.worktree_orphan_sweep",
            "host inventory unavailable; cannot prove no live worktree owner — skipping all deletions this run (fail-closed)"
        );
        return Ok(report);
    };

    for dir_path in collect_child_directories_off_runtime(worktrees_root.to_path_buf()).await? {
        report.scanned_dirs += 1;

        // A managed-root container is never a flat-root candidate; its children are the
        // managed worktrees the flat scan would miss.
        let container = dir_path.clone();
        if run_blocking_filesystem(move || is_managed_root_child(&container)).await? {
            sweep_managed_root(&dir_path, active_cwds, &live_host_paths, &mut report).await?;
            continue;
        }

        if let Some(reason) = sweep_preservation(&dir_path, active_cwds, &live_host_paths) {
            record_preserved(&mut report.preserved, &dir_path, reason);
            continue;
        }

        if !is_runtime_named_worktree(&dir_path) {
            report.protected_unmatched += 1;
            record_preserved(&mut report.preserved, &dir_path, "unmatched_name");
            continue;
        }

        report.orphan_count += 1;
        let outcome = remove_orphan_worktree(&dir_path).await;
        record_removal(
            &dir_path,
            outcome,
            &mut report.removed_dirs,
            &mut report.errors,
            &mut report.preserved,
        );
    }

    Ok(report)
}

/// Sweeps unowned worktrees one level inside a managed-root child (`worktrees/<repo>/`).
///
/// Removal uses [`crate::services::git::cleanup_managed_worktree`] (keeps dirty and
/// unmerged trees) or the missing-`.git` fallback, never the flat-root `--force` path.
async fn sweep_managed_root(
    repo_root_dir: &Path,
    active_cwds: &HashSet<String>,
    live_host_paths: &HashSet<String>,
    report: &mut SweepReport,
) -> Result<()> {
    for wt_path in collect_child_directories_off_runtime(repo_root_dir.to_path_buf()).await? {
        report.managed_scanned += 1;
        if let Some(reason) = sweep_preservation(&wt_path, active_cwds, live_host_paths) {
            record_preserved(&mut report.preserved, &wt_path, reason);
            continue;
        }

        // A new worktree may look unowned only because its dispatch row has not landed.
        let age_path = wt_path.clone();
        if run_blocking_filesystem(move || {
            is_freshly_provisioned(&age_path, MANAGED_FRESH_PROVISION_MIN_AGE)
        })
        .await?
        {
            report.protected_fresh += 1;
            record_preserved(&mut report.preserved, &wt_path, "fresh");
            continue;
        }

        report.orphan_count += 1;
        let outcome = cleanup_managed_candidate_off_runtime(wt_path.clone()).await;
        record_removal(
            &wt_path,
            outcome,
            &mut report.managed_removed,
            &mut report.errors,
            &mut report.preserved,
        );
    }
    Ok(())
}

async fn cleanup_managed_candidate_off_runtime(path: PathBuf) -> Result<RemovalResult> {
    run_blocking_filesystem(move || cleanup_managed_candidate(&path)).await
}

fn cleanup_managed_candidate(path: &Path) -> RemovalResult {
    if let Some(repo_root) = infer_repo_root_from_worktree(path) {
        let result = crate::services::git::cleanup_managed_worktree(
            &repo_root.to_string_lossy(),
            &path.to_string_lossy(),
        );
        return result.preserved.map_or(Ok(()), Err);
    }
    let reason = if !git_pointer_missing(path) {
        "git_pointer_unreadable"
    } else if is_old_enough(path, MANAGED_CANCEL_LEAK_BACKSTOP) {
        return cleanup(path, Removal::Plain);
    } else {
        "backstop_age"
    };
    log_preserved(path, reason);
    Err(reason)
}

/// Cwds of resumable sessions, so the next turn's `--resume` still finds its worktree.
///
/// Keyed on a non-null provider session GUID (clearing a session nulls it); the 30-day
/// `COALESCE(last_heartbeat, created_at)` window only bounds disk use. Only the latest
/// row per channel is kept, so each channel pins at most one worktree.
async fn fetch_resumable_cwds(pool: &PgPool) -> Result<HashSet<String>> {
    let cwds: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT ON (COALESCE(channel_id, thread_channel_id, session_key)) cwd
         FROM sessions
         WHERE cwd IS NOT NULL
           AND cwd <> ''
           AND (claude_session_id IS NOT NULL OR raw_provider_session_id IS NOT NULL)
           AND COALESCE(last_heartbeat, created_at) >= NOW() - INTERVAL '30 days'
         ORDER BY COALESCE(channel_id, thread_channel_id, session_key),
                  COALESCE(last_heartbeat, created_at) DESC",
    )
    .fetch_all(pool)
    .await?;

    Ok(cwds.into_iter().collect())
}

/// True when `candidate` is `dir` or lies under it at a `/` boundary, so a cwd or pane
/// in a subdirectory still protects the worktree root.
fn path_equals_or_nested_under(candidate: &str, dir: &str) -> bool {
    candidate
        .strip_prefix(dir)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Minimum mtime age before a managed dir with no `.git` (a cancel leak that terminal
/// cleanup never removed) may be plain-deleted.
const MANAGED_CANCEL_LEAK_BACKSTOP: Duration = Duration::from_secs(60 * 60 * 24); // 24h

/// Creation-age floor before a managed worktree may be deleted. Dispatch creation
/// provisions the worktree before committing its `task_dispatches` row, so a keep-set
/// snapshot taken in between sees it unowned. Creation age, not idle time, because a
/// new worktree can go idle right after a build, before its row lands.
const MANAGED_FRESH_PROVISION_MIN_AGE: Duration = Duration::from_secs(60 * 30); // 30m

/// Name prefixes never swept by either pass, whatever the owner signals say. Deploy
/// worktrees (`release-main-deploy-*`) have no dispatch, session or tmux owner, so an
/// owner check would always pick them; the runtime never creates `release-*` names,
/// so this cannot hide a real orphan.
const PROTECTED_INFRA_NAME_PREFIXES: &[&str] = &["release-"];

/// True when `dir`'s final segment starts with one of `prefixes`, case-insensitive.
/// Only the name is checked because the scan root itself lives under `~/.adk/release/`.
fn name_has_prefix(dir: &Path, prefixes: &[&str]) -> bool {
    let Some(name) = dir.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    prefixes.iter().any(|prefix| lower.starts_with(prefix))
}

/// True when the dir name is one the runtime creates for per-channel worktrees:
/// `claude-`, `codex-adk-cdx` or `wt-` prefixes, case-insensitive. Anything else
/// (`worker-*`, `integration-*`, plain `codex-*`, `fix-*`, …) is a manual dev worktree
/// and is never a discard candidate.
fn is_runtime_named_worktree(dir: &Path) -> bool {
    name_has_prefix(dir, &["claude-", "codex-adk-cdx", "wt-"])
}

/// True when `dir` is a managed-root container (`worktrees/<repo>/`): no `.git` of its
/// own, but at least one child directory that has one.
fn is_managed_root_child(dir: &Path) -> bool {
    !dir.join(".git").exists() && child_directories(dir).any(|child| child.join(".git").exists())
}

/// True when `dir`'s mtime is at least `min_age` old; an unreadable mtime is `false`,
/// so an unknown age never licenses a delete.
fn is_old_enough(dir: &Path, min_age: Duration) -> bool {
    let modified = dir.metadata().and_then(|metadata| metadata.modified());
    modified.is_ok_and(|at| at.elapsed().is_ok_and(|age| age >= min_age))
}

/// True when `dir` is younger than `min_age` by birth time (mtime where unsupported).
/// An unreadable or future timestamp counts as fresh: doubt means keep.
fn is_freshly_provisioned(dir: &Path, min_age: Duration) -> bool {
    let created = dir
        .metadata()
        .and_then(|metadata| metadata.created().or_else(|_| metadata.modified()));
    !created.is_ok_and(|at| at.elapsed().is_ok_and(|age| age >= min_age))
}

/// True when any kept cwd is `dir` or nested under it (subshells may sit in `src/`).
fn is_dir_active(dir: &Path, active_cwds: &HashSet<String>) -> bool {
    let dir_str = dir.to_string_lossy();
    active_cwds
        .iter()
        .any(|cwd| path_equals_or_nested_under(cwd, dir_str.as_ref()))
}

fn sweep_preservation(
    dir: &Path,
    kept_cwds: &HashSet<String>,
    live_host_paths: &HashSet<String>,
) -> Option<Preservation> {
    if name_has_prefix(dir, PROTECTED_INFRA_NAME_PREFIXES) {
        Some("protected_infrastructure")
    } else if is_dir_active(dir, kept_cwds) {
        Some("database_owner")
    } else {
        has_live_host_owner(dir, live_host_paths).then_some("host_owner")
    }
}

pub(super) fn has_live_host_owner(dir: &Path, live_host_paths: &HashSet<String>) -> bool {
    is_dir_active(dir, live_host_paths)
        || dir
            .canonicalize()
            .is_ok_and(|canonical| is_dir_active(&canonical, live_host_paths))
}

pub(super) async fn collect_live_host_paths(
    pool: Option<&PgPool>,
) -> Result<Option<HashSet<String>>> {
    let Some(pool) = pool else {
        return Ok(None);
    };
    let rows = live_owners::hosted_cwds(pool).await?;
    run_blocking_filesystem(move || live_owners::with_sessions(live_owners::probe()?, rows)).await
}

pub(super) fn record_removal(
    path: &Path,
    outcome: Result<RemovalResult>,
    removed: &mut u64,
    errors: &mut u64,
    preserved: &mut PreservedCounts,
) {
    match outcome {
        Ok(Ok(())) => *removed += 1,
        Ok(Err(reason)) => {
            *preserved.entry(reason).or_default() += 1;
            *errors += u64::from(reason.ends_with("_remove_failed"));
        }
        Err(_) => {
            record_preserved(preserved, path, "worker_failed");
            *errors += 1;
        }
    }
}

pub(super) async fn remove_orphan_worktree(path: &Path) -> Result<RemovalResult> {
    let path = path.to_path_buf();
    run_blocking_filesystem(move || remove_orphan_worktree_blocking(&path)).await
}

fn remove_orphan_worktree_blocking(path: &Path) -> RemovalResult {
    if let Some(repo) = infer_repo_root_from_worktree(path) {
        cleanup(path, Removal::Git(&repo, false, None))
    } else {
        cleanup(path, Removal::Plain)
    }
}

/// True only when `path/.git` is proven absent. A managed worktree whose parent repo could
/// not be resolved may be plain-deleted only then, after [`MANAGED_CANCEL_LEAK_BACKSTOP`];
/// an unreadable pointer may belong to a registered, possibly dirty worktree.
fn git_pointer_missing(path: &Path) -> bool {
    matches!(
        path.join(".git").symlink_metadata(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    )
}

fn infer_repo_root_from_worktree(path: &Path) -> Option<PathBuf> {
    let git_file = path.join(".git");
    let contents = std::fs::read_to_string(&git_file).ok()?;
    let gitdir = contents
        .lines()
        .find_map(|line| line.strip_prefix("gitdir: "))
        .map(str::trim)?;
    let gitdir = path.join(gitdir).canonicalize().ok()?;
    let worktrees = gitdir.parent()?;
    let repo_dot_git = worktrees.parent()?;
    if worktrees.file_name()? != "worktrees" || repo_dot_git.file_name()? != ".git" {
        return None;
    }
    repo_dot_git.parent().map(Path::to_path_buf)
}

#[cfg(test)]
mod resumable_keep_set_tests {
    use super::is_dir_active;
    use std::collections::HashSet;
    use std::path::Path;

    #[test]
    fn nested_resumable_cwd_protects_worktree_root() {
        let dir = "/home/u/.adk/release/worktrees/claude-chan-20260101-000000";
        let nested = format!("{dir}/src/services");
        let mut keep: HashSet<String> = HashSet::new();
        keep.insert(nested);
        assert!(is_dir_active(Path::new(dir), &keep));
    }
}

#[cfg(test)]
mod naming_whitelist_tests {
    use super::is_runtime_named_worktree;
    use std::path::Path;

    fn wt(name: &str) -> std::path::PathBuf {
        Path::new("/home/u/.adk/release/worktrees").join(name)
    }

    #[test]
    fn manual_dev_worktrees_are_never_discard_candidates() {
        for manual in [
            "worker-1",
            "integration-main",
            "codex-scratch", // plain `codex-*` (NOT the `codex-adk-cdx` runtime form)
            "release-2026",
            "fix-3231",
            "e2e-relay",
            "main",
        ] {
            assert!(
                !is_runtime_named_worktree(&wt(manual)),
                "manual dev worktree {manual:?} must never be a discard candidate"
            );
        }
    }
}

#[cfg(test)]
mod phantom_sweep_decision_tests {
    //! Owner-check cases, including a phantom worktree left behind by a rotation.
    use super::{has_live_host_owner, sweep_preservation};
    use std::collections::HashSet;
    use std::path::Path;

    const ORIGINAL: &str = "/home/u/.adk/release/worktrees/claude-adk-cc-20260607-113822";
    const PHANTOM: &str = "/home/u/.adk/release/worktrees/claude-adk-cc-20260607-212437";

    #[test]
    fn divorced_phantom_with_no_owner_is_swept() {
        let mut kept: HashSet<String> = HashSet::new();
        kept.insert(ORIGINAL.to_string());
        let mut live: HashSet<String> = HashSet::new();
        live.insert(ORIGINAL.to_string());

        assert!(
            sweep_preservation(Path::new(PHANTOM), &kept, &live).is_none(),
            "a phantom worktree that is neither a kept cwd nor a live tmux pane must be swept"
        );
    }

    #[test]
    fn live_pane_in_subdir_keeps_worktree() {
        let kept: HashSet<String> = HashSet::new();
        let mut live: HashSet<String> = HashSet::new();
        live.insert(format!("{ORIGINAL}/src/services"));

        assert!(
            has_live_host_owner(Path::new(ORIGINAL), &live),
            "a live pane nested under the worktree must be recognized as an owner"
        );
        assert!(
            sweep_preservation(Path::new(ORIGINAL), &kept, &live).is_some(),
            "a worktree whose live pane sits in a subdir must never be swept"
        );
    }

    #[test]
    fn sibling_prefix_pane_does_not_keep_worktree() {
        let kept: HashSet<String> = HashSet::new();
        let mut live: HashSet<String> = HashSet::new();
        // `ORIGINAL` + suffix without a path separator — a different directory.
        live.insert(format!("{ORIGINAL}-sibling"));

        assert!(!has_live_host_owner(Path::new(ORIGINAL), &live));
        assert!(sweep_preservation(Path::new(ORIGINAL), &kept, &live).is_none());
    }
}

#[cfg(test)]
mod deploy_worktree_protection_tests {
    use super::sweep_preservation;
    use std::collections::HashSet;
    use std::path::Path;

    const DEPLOY: &str = "/home/u/.adk/release/worktrees/release-main-deploy-20260530";

    #[test]
    fn deploy_worktree_is_never_swept_when_all_keep_conditions_miss() {
        let kept: HashSet<String> = HashSet::new();
        let live: HashSet<String> = HashSet::new(); // tmux up, zero AgentDesk panes
        assert!(
            sweep_preservation(Path::new(DEPLOY), &kept, &live).is_some(),
            "the release deploy worktree must survive even with no owner in any keep-set"
        );
    }
}

#[cfg(test)]
mod resumable_keep_set_query_pg_tests {
    //! Runs the real `fetch_resumable_cwds` query against Postgres.
    use super::fetch_resumable_cwds;
    use crate::db::test_postgres_db::TestPostgresDb;

    #[allow(clippy::too_many_arguments)]
    async fn seed(
        pool: &sqlx::PgPool,
        session_key: &str,
        channel_id: Option<&str>,
        cwd: &str,
        claude_session_id: Option<&str>,
        heartbeat_sql: &str,
        created_sql: &str,
    ) {
        let query = format!(
            "INSERT INTO sessions \
             (session_key, provider, status, cwd, channel_id, claude_session_id, \
              last_heartbeat, created_at) \
             VALUES ($1, 'claude', 'idle', $2, $3, $4, {heartbeat_sql}, {created_sql})"
        );
        sqlx::query(sqlx::AssertSqlSafe(query))
            .bind(session_key)
            .bind(cwd)
            .bind(channel_id)
            .bind(claude_session_id)
            .execute(pool)
            .await
            .expect("seed sessions row");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn keep_set_is_guid_primary_and_per_channel() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        // (1) fresh resumable session with a GUID → KEPT.
        seed(
            &pool,
            "k-fresh",
            Some("1001"),
            "/wt/fresh",
            Some("sid-fresh"),
            "NOW()",
            "NOW()",
        )
        .await;
        // (2) GUID but never heartbeated → kept.
        seed(
            &pool,
            "k-null-hb",
            Some("1002"),
            "/wt/null-hb",
            Some("sid-null"),
            "NULL",
            "NOW()",
        )
        .await;
        // (3) GUID row older than the 30-day backstop → excluded.
        seed(
            &pool,
            "k-stale",
            Some("1003"),
            "/wt/stale",
            Some("sid-stale"),
            "NOW() - INTERVAL '60 days'",
            "NOW() - INTERVAL '60 days'",
        )
        .await;
        // (4) cleared GUID → excluded, even with a fresh heartbeat.
        seed(
            &pool,
            "k-no-sid",
            Some("1004"),
            "/wt/no-sid",
            None,
            "NOW()",
            "NOW()",
        )
        .await;
        // (5) two sessions on one channel → only the latest cwd is kept.
        seed(
            &pool,
            "k-chan5-old",
            Some("1005"),
            "/wt/chan5-old",
            Some("sid-5-old"),
            "NOW() - INTERVAL '3 hours'",
            "NOW() - INTERVAL '3 hours'",
        )
        .await;
        seed(
            &pool,
            "k-chan5-new",
            Some("1005"),
            "/wt/chan5-new",
            Some("sid-5-new"),
            "NOW() - INTERVAL '10 minutes'",
            "NOW() - INTERVAL '10 minutes'",
        )
        .await;

        let kept = fetch_resumable_cwds(&pool).await.expect("query keep-set");

        assert!(
            kept.contains("/wt/fresh"),
            "fresh resumable cwd must be kept"
        );
        assert!(
            kept.contains("/wt/null-hb"),
            "#3231: a GUID row that never heartbeated must survive until the 30d backstop"
        );
        assert!(
            !kept.contains("/wt/stale"),
            "a GUID row beyond the 30d far backstop must be collectable"
        );
        assert!(
            !kept.contains("/wt/no-sid"),
            "#3231: a cleared (NULL) GUID has nothing to resume into → not kept"
        );
        assert!(
            kept.contains("/wt/chan5-new"),
            "the latest session for a channel must keep its worktree"
        );
        assert!(
            !kept.contains("/wt/chan5-old"),
            "an older session for the same channel must NOT add a second worktree"
        );

        pool.close().await;
        pg_db.drop().await;
    }
}

#[cfg(test)]
mod blocking_directory_walk_tests {
    use super::{
        BLOCKING_CALL_SITE_OBSERVER, SweepReport, cleanup_managed_candidate_off_runtime,
        collect_child_directories_off_runtime, record_removal, remove_orphan_worktree,
    };
    use std::sync::mpsc;
    use std::time::Duration;

    static BLOCKING_CALL_SITE_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn install_observer() -> mpsc::Receiver<std::thread::ThreadId> {
        let (sender, receiver) = mpsc::channel();
        *BLOCKING_CALL_SITE_OBSERVER
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(sender);
        receiver
    }

    fn observed_thread(receiver: mpsc::Receiver<std::thread::ThreadId>) -> std::thread::ThreadId {
        let observed = receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("call-site observer must run");
        *BLOCKING_CALL_SITE_OBSERVER
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
        observed
    }

    #[tokio::test(flavor = "current_thread")]
    async fn root_enumerator_call_site_runs_off_the_runtime_thread() {
        let _test_guard = BLOCKING_CALL_SITE_TEST_LOCK.lock().await;
        let runtime_thread = std::thread::current().id();
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("child")).unwrap();
        let observer = install_observer();

        let directories = collect_child_directories_off_runtime(temp.path().to_path_buf())
            .await
            .unwrap();

        assert_eq!(directories, vec![temp.path().join("child")]);
        assert_ne!(observed_thread(observer), runtime_thread);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn managed_cleanup_call_site_runs_off_the_runtime_thread() {
        let _test_guard = BLOCKING_CALL_SITE_TEST_LOCK.lock().await;
        let runtime_thread = std::thread::current().id();
        let temp = tempfile::tempdir().unwrap();
        let candidate = temp.path().join("candidate");
        std::fs::create_dir(&candidate).unwrap();
        let observer = install_observer();

        assert_eq!(
            cleanup_managed_candidate_off_runtime(candidate)
                .await
                .unwrap(),
            Err("backstop_age")
        );
        assert_ne!(observed_thread(observer), runtime_thread);
    }

    #[test]
    fn managed_cleanup_failure_increments_error_count() {
        let mut report = SweepReport::default();
        record_removal(
            std::path::Path::new("/managed/worktree"),
            Ok(Err("git_remove_failed")),
            &mut report.managed_removed,
            &mut report.errors,
            &mut report.preserved,
        );

        assert_eq!(report.managed_removed, 0);
        assert_eq!(
            report.errors, 1,
            "managed cleanup failures must be reported"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn orphan_removal_call_site_runs_off_the_runtime_thread() {
        let _test_guard = BLOCKING_CALL_SITE_TEST_LOCK.lock().await;
        let runtime_thread = std::thread::current().id();
        let temp = tempfile::tempdir().unwrap();
        let observer = install_observer();

        let _ = remove_orphan_worktree(&temp.path().join("missing"))
            .await
            .unwrap();
        assert_ne!(observed_thread(observer), runtime_thread);
    }
}

#[cfg(test)]
mod managed_root_recursion_tests {
    //! Managed-root recursion against a real repo and managed worktree on disk.
    use super::is_managed_root_child;
    use crate::services::git::GitCommand;
    use std::path::Path;
    // Git-spawning tests hold the env lock across their git calls, not just env writes:
    // other tests mutate `PATH` (bare `git` lookup) and `AGENTDESK_ROOT_DIR`.

    fn env_lock() -> crate::config::test_env_lock::SharedTestEnvLockGuard {
        crate::config::test_env_lock::acquire_shared_test_env_lock()
    }

    /// Runs git via `GitCommand` (an audit gate bans raw `Command::new("git")` here).
    /// A spawn failure panics separately: it means git never ran, not that it failed.
    fn git(repo: &Path, args: &[&str]) {
        let output = GitCommand::new()
            .repo(repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .run_output()
            .unwrap_or_else(|error| panic!("git {args:?} could not be spawned: {error}"));
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    /// Builds a repo whose `origin/main` equals `main`, plus a managed worktree at that
    /// commit. Returns `(worktrees_root, managed_root, managed_worktree_path)`.
    fn setup_repo_with_managed_worktree(
        base: &Path,
    ) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let repo = base.join("agentdesk");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("README"), b"x").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "init"]);
        // A self-referencing `origin/main` so `merge-base --is-ancestor` works.
        let head = repo.join(".git/refs/heads/main");
        let origin = repo.join(".git/refs/remotes/origin");
        std::fs::create_dir_all(&origin).unwrap();
        std::fs::copy(&head, origin.join("main")).unwrap();

        // Mirrors `managed_worktrees_root`: `worktrees/<repo_name>/`.
        let worktrees_root = base.join("worktrees");
        let managed_root = worktrees_root.join("agentdesk");
        std::fs::create_dir_all(&managed_root).unwrap();
        let wt = managed_root.join("issue-3231-20260607");
        // Detached because `main` is already checked out in the primary worktree.
        git(
            &repo,
            &["worktree", "add", "--detach", wt.to_str().unwrap(), "main"],
        );
        (worktrees_root, managed_root, wt)
    }

    #[test]
    fn managed_root_child_is_classified_and_worktree_is_not() {
        let tmp = tempfile::tempdir().unwrap();
        // Only setup spawns git; the classifier touches no process-global state.
        let (_root, managed_root, wt) = {
            let _lock = env_lock();
            setup_repo_with_managed_worktree(tmp.path())
        };
        assert!(
            is_managed_root_child(&managed_root),
            "worktrees/<repo>/ must be recognized as a managed-root container"
        );
        assert!(
            !is_managed_root_child(&wt),
            "a registered git worktree must not be treated as a managed root"
        );
    }

    /// Runs `body` with the env lock held and `AGENTDESK_ROOT_DIR` at a temp root that
    /// holds the repo, so `is_managed_worktree_path` accepts the worktree.
    fn with_managed_root_env<R>(body: impl FnOnce(&Path, &Path, &Path, &Path) -> R) -> R {
        let _guard = env_lock();
        let tmp = tempfile::tempdir().unwrap();
        let _root_env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            tmp.path(),
        );
        let (worktrees_root, managed_root, wt) = setup_repo_with_managed_worktree(tmp.path());
        let repo = tmp.path().join("agentdesk");
        body(&repo, &worktrees_root, &managed_root, &wt)
    }

    use crate::config::test_env::panic_probe::{assert_root_restored, checkpoint};

    fn exercise_managed_worktree_root() {
        with_managed_root_env(|repo, _, _, _| {
            checkpoint(&[("AGENTDESK_ROOT_DIR", repo.parent().unwrap().as_os_str())])
        })
    }

    #[test]
    fn managed_worktree_root_restores_env_after_panic_present() {
        assert_root_restored(true, exercise_managed_worktree_root);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn terminal_managed_worktree_is_swept_via_recursion() {
        with_managed_root_env(|repo, worktrees_root, _managed_root, wt| {
            assert!(wt.exists());
            // Tests the removal step the recursion delegates to, not the owner check.
            let cleanup = crate::services::git::cleanup_managed_worktree(
                repo.to_str().unwrap(),
                wt.to_str().unwrap(),
            );
            // Every guard fails closed, so print the skip counters: an impossible skip
            // (dirty or unmerged here) means git failed to spawn.
            assert_eq!(
                cleanup.removed,
                1,
                "clean+merged managed worktree is removed \
                 (skipped_dirty={} skipped_unmerged={} skipped_unmanaged={} failed={} \
                 AGENTDESK_ROOT_DIR={:?} wt={})",
                cleanup.skipped_dirty,
                cleanup.skipped_unmerged,
                cleanup.skipped_unmanaged,
                cleanup.failed,
                std::env::var("AGENTDESK_ROOT_DIR").ok(),
                wt.display(),
            );
            assert!(!wt.exists(), "managed worktree dir is gone after cleanup");
            assert!(worktrees_root.exists());
        });
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn terminal_managed_worktree_is_preserved_without_cwd_inventory() {
        with_managed_root_env(|repo, worktrees_root, _managed_root, wt| {
            let cleanup = crate::services::git::cleanup_managed_worktree(
                repo.to_str().unwrap(),
                wt.to_str().unwrap(),
            );
            assert_eq!(cleanup.removed, 0);
            assert_eq!(cleanup.preserved, Some("cwd_query_failed"));
            assert!(wt.is_dir());
            assert!(worktrees_root.is_dir());
        });
    }

    #[test]
    fn dirty_managed_worktree_is_preserved() {
        with_managed_root_env(|repo, _worktrees_root, _managed_root, wt| {
            std::fs::write(wt.join("DIRTY"), b"uncommitted").unwrap();
            let cleanup = crate::services::git::cleanup_managed_worktree(
                repo.to_str().unwrap(),
                wt.to_str().unwrap(),
            );
            assert_eq!(
                cleanup.removed, 0,
                "dirty managed worktree must NOT be removed"
            );
            assert_eq!(cleanup.skipped_dirty, 1);
            assert!(wt.exists(), "dirty managed worktree dir survives");
        });
    }
}

#[cfg(test)]
mod git_pointer_fallback_tests {
    use super::git_pointer_missing;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use super::live_owners::{probe, with_sessions};
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use super::remove_orphan_worktree_blocking;
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    use super::{Removal, cleanup};
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use super::{SweepReport, sweep_with_owners};
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedObservation, HostedState, test_support as hosted,
    };
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use crate::services::git::GitCommand;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use crate::services::process::reaping::CommandReapExt;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use crate::services::session_host::herdr_socket_rig_tests::{
        HerdrRig, KEY, NODE, PANE, SESSION,
    };
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use serde_json::json;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use std::collections::HashSet;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use std::os::unix::fs::symlink;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use std::path::{Path, PathBuf};
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use std::process::{Command, Stdio};

    #[test]
    fn present_git_file_is_classified_present_unreadable() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("registered");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".git"), b"garbage-not-a-gitdir-pointer").unwrap();
        assert!(!git_pointer_missing(&dir));
        assert!(dir.exists());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn remove_dir_all_plain_removes_only_existing_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("leftover");
        std::fs::create_dir_all(dir.join("nested")).unwrap();
        std::fs::write(dir.join("file"), b"x").unwrap();
        cleanup(&dir, Removal::Plain).expect("plain remove succeeds");
        assert!(!dir.exists());
        assert!(cleanup(&dir, Removal::Plain).is_err());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn plain_cleanup_preserves_directory_without_cwd_inventory() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("leftover");
        std::fs::create_dir(&dir).unwrap();
        let marker = dir.join("file");
        std::fs::write(&marker, b"keep").unwrap();

        assert_eq!(cleanup(&dir, Removal::Plain), Err("cwd_query_failed"));
        assert_eq!(std::fs::read(marker).unwrap(), b"keep");
        assert_eq!(
            cleanup(&tmp.path().join("missing"), Removal::Plain),
            Err("path_unavailable")
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn git(cwd: &Path, args: &[&str]) -> String {
        GitCommand::new()
            .repo(cwd)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Cleaner test")
            .env("GIT_AUTHOR_EMAIL", "cleaner@example.invalid")
            .env("GIT_COMMITTER_NAME", "Cleaner test")
            .env("GIT_COMMITTER_EMAIL", "cleaner@example.invalid")
            .run_text()
            .unwrap()
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn with_worktree(test: impl FnOnce(PathBuf)) {
        let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "--allow-empty", "-qm", "base"]);
        let path = root.join("claude-cleanup");
        git(
            &repo,
            &["worktree", "add", "-q", "--detach", path.to_str().unwrap()],
        );
        test(path);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    type CleanupEvent = (
        tracing::Level,
        std::collections::BTreeMap<&'static str, String>,
    );

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn capture_cleanup_events(path: &Path) -> (Result<(), &'static str>, Vec<CleanupEvent>) {
        use std::collections::BTreeMap;
        use std::fmt::Debug;
        use std::sync::{Arc, Mutex};
        use tracing::field::{Field, Visit};
        use tracing::{Event, Subscriber};
        use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

        #[derive(Default)]
        struct Fields(BTreeMap<&'static str, String>);

        impl Visit for Fields {
            fn record_str(&mut self, field: &Field, value: &str) {
                self.0.insert(field.name(), value.to_owned());
            }

            fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
                self.0.insert(field.name(), format!("{value:?}"));
            }
        }

        struct Capture(Arc<Mutex<Vec<CleanupEvent>>>);

        impl<S: Subscriber> Layer<S> for Capture {
            fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
                let mut fields = Fields::default();
                event.record(&mut fields);
                if fields.0.remove("message").as_deref() == Some("worktree cleanup completed") {
                    self.0
                        .lock()
                        .unwrap()
                        .push((*event.metadata().level(), fields.0));
                }
            }
        }

        crate::logging::test_capture::pin_callsite_interest();
        let events = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::registry().with(Capture(Arc::clone(&events)));
        let result =
            tracing::subscriber::with_default(subscriber, || remove_orphan_worktree_blocking(path));
        let captured = std::mem::take(&mut *events.lock().unwrap());
        (result, captured)
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn guarded_cleanup_logs_branch_and_head_once_on_removal() {
        for branch in ["audit/topic", "detached"] {
            with_worktree(|path| {
                if branch != "detached" {
                    git(&path, &["switch", "-c", branch]);
                    git(&path, &["tag", branch]);
                }
                let head = git(&path, &["rev-parse", "--verify", "HEAD"]);
                let (result, events) = capture_cleanup_events(&path);

                assert_eq!(result, Ok(()));
                assert!(!path.exists());
                assert_eq!(events.len(), 1);
                let (level, fields) = &events[0];
                assert_eq!(*level, tracing::Level::INFO);
                assert_eq!(fields.get("path"), Some(&path.display().to_string()));
                assert_eq!(
                    fields.get("reason").map(String::as_str),
                    Some("removed_unowned")
                );
                assert_eq!(fields.get("branch").map(String::as_str), Some(branch));
                assert_eq!(fields.get("head").map(String::as_str), Some(head.trim()));
            });
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn guarded_cleanup_emits_no_success_on_preservation() {
        for reason in ["live_cwd", "unreachable_head", "git_remove_failed"] {
            with_worktree(|path| {
                let child = match reason {
                    "live_cwd" => Some(
                        Command::new("/bin/cat")
                            .current_dir(&path)
                            .stdin(Stdio::piped())
                            .stdout(Stdio::null())
                            .spawn_reaping()
                            .unwrap(),
                    ),
                    "unreachable_head" => {
                        git(&path, &["commit", "--allow-empty", "-qm", "unreferenced"]);
                        None
                    }
                    "git_remove_failed" => {
                        std::fs::write(path.join("untracked"), b"user work").unwrap();
                        None
                    }
                    _ => unreachable!(),
                };
                let (result, events) = capture_cleanup_events(&path);

                assert_eq!(result, Err(reason));
                assert!(path.is_dir());
                assert!(events.is_empty(), "{reason}: {events:?}");
                drop(child);
            });
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn guarded_cleanup_preserves_untracked_worktree() {
        with_worktree(|path| {
            let file = path.join("untracked");
            std::fs::write(&file, b"user work").unwrap();
            assert_eq!(
                remove_orphan_worktree_blocking(&path),
                Err("git_remove_failed")
            );
            assert_eq!(std::fs::read(file).unwrap(), b"user work");
        });
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn guarded_cleanup_preserves_modified_or_locked_worktree() {
        with_worktree(|path| {
            let file = path.join("tracked");
            std::fs::write(&file, b"original").unwrap();
            git(&path, &["add", "tracked"]);
            git(&path, &["commit", "-qm", "tracked fixture"]);
            git(&path, &["tag", "keep-fixture"]);
            std::fs::write(&file, b"modified").unwrap();
            assert_eq!(
                remove_orphan_worktree_blocking(&path),
                Err("git_remove_failed")
            );
            assert_eq!(std::fs::read(&file).unwrap(), b"modified");

            git(&path, &["restore", "tracked"]);
            let repo = path.with_file_name("repo");
            git(&repo, &["worktree", "lock", path.to_str().unwrap()]);
            assert_eq!(
                remove_orphan_worktree_blocking(&path),
                Err("git_remove_failed")
            );
            assert!(path.is_dir());
            assert!(git(&repo, &["worktree", "list", "--porcelain"]).contains("\nlocked"));
        });
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn guarded_cleanup_preserves_live_process_cwd() {
        with_worktree(|path| {
            let nested = path.join("nested");
            std::fs::create_dir(&nested).unwrap();
            let child = Command::new("/bin/cat")
                .current_dir(&nested)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn_reaping()
                .unwrap();
            assert_eq!(remove_orphan_worktree_blocking(&path), Err("live_cwd"));
            assert!(nested.is_dir());

            let alias = path.with_file_name("claude-alias");
            symlink(&path, &alias).unwrap();
            assert_eq!(remove_orphan_worktree_blocking(&alias), Err("live_cwd"));
            assert!(alias.is_symlink());
            assert!(nested.is_dir());
            drop(child);
        });
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn guarded_cleanup_removes_clean_unowned_worktree() {
        with_worktree(|path| {
            remove_orphan_worktree_blocking(&path).unwrap();
            assert!(!path.exists());
        });
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn guarded_cleanup_preserves_unreachable_head() {
        with_worktree(|path| {
            git(&path, &["commit", "--allow-empty", "-qm", "unreferenced"]);
            assert!(git(&path, &["for-each-ref", "--contains=HEAD"]).is_empty());
            assert_eq!(
                remove_orphan_worktree_blocking(&path),
                Err("unreachable_head")
            );
            assert!(path.is_dir());
        });
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn guarded_cleanup_preserves_head_only_in_worktree_refs() {
        with_worktree(|path| {
            git(&path, &["commit", "--allow-empty", "-qm", "private commit"]);
            git(&path, &["update-ref", "refs/worktree/keep", "HEAD"]);
            assert_eq!(
                remove_orphan_worktree_blocking(&path),
                Err("unreachable_head")
            );
            assert!(path.is_dir());
        });
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn guarded_cleanup_real_pid_inventory_removes_unowned_worktree() {
        with_worktree(|path| {
            let alias = path.with_file_name("claude-alias");
            symlink(&path, &alias).unwrap();
            remove_orphan_worktree_blocking(&alias).unwrap();
            assert!(!path.exists());
        });
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn sweep(path: &Path, owners: Option<HashSet<String>>) -> SweepReport {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(sweep_with_owners(
                path.parent().unwrap(),
                SweepReport::default(),
                &HashSet::new(),
                owners,
            ))
            .unwrap()
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn herdr_answer(rig: &HerdrRig, cwd: &Path, foreground: Option<&Path>) {
        rig.show_panes(&[PANE]);
        rig.answer(
            "pane.get",
            json!({"type":"pane_info","pane":{
                "pane_id":PANE,"workspace_id":"w1","tab_id":"w1:1","revision":1,
                "cwd":cwd,"foreground_cwd":foreground
            }}),
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn sweep_without_active_host_cwd_deletes_only_the_retired_unowned_worktree() {
        with_worktree(|path| {
            let retired = hosted::record(&hosted::owner("42"), "old", HostedState::Retired);
            let lookup = HostedLookup::Found(HostedObservation::for_test(
                42,
                Some(hosted::wire(&retired)),
            ));
            let owners = with_sessions(
                HashSet::new(),
                vec![(Some(path.display().to_string()), lookup)],
            );
            let report = sweep(&path, owners);
            assert_eq!(report.removed_dirs, 1);
            assert!(!path.exists());
        });
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn sweep_keeps_worktree_used_by_live_herdr_execution() {
        with_worktree(|path| {
            let rig = HerdrRig::start();
            let registry = rig.registry_on_this_thread();
            herdr_answer(&rig, &path, None);
            let recorded = path.with_file_name("wt-recorded");
            std::fs::create_dir(&recorded).unwrap();
            let mut owner = hosted::owner("42");
            owner.owner_node = NODE.into();
            let mut record = hosted::record(&owner, "live", HostedState::Bound);
            let location = record.location.as_mut().unwrap();
            location.execution_node = NODE.into();
            location.endpoint_config_key = KEY.into();
            location.socket_addr = rig.socket().display().to_string();
            location.named_session = SESSION.into();
            location.pane_id = PANE.into();
            let lookup =
                HostedLookup::Found(HostedObservation::for_test(42, Some(hosted::wire(&record))));
            let owners = probe().and_then(|paths| {
                with_sessions(paths, vec![(Some(recorded.display().to_string()), lookup)])
            });
            let report = sweep(&path, owners);
            assert!(path.is_dir() && recorded.is_dir());
            assert!(report.scanned_dirs > 0);
            assert_eq!(report.orphan_count, 0);
            drop(registry);
        });
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn sweep_keeps_live_host_path_nested_under_worktree() {
        with_worktree(|path| {
            let nested = path.join("src");
            std::fs::create_dir(&nested).unwrap();
            let alias = path.with_file_name("alias");
            symlink(&nested, &alias).unwrap();
            let rig = HerdrRig::start();
            let registry = rig.registry_on_this_thread();
            herdr_answer(&rig, Path::new("/other"), Some(&alias));
            let report = sweep(&path, probe());
            assert!(report.scanned_dirs > 0);
            assert_eq!(report.orphan_count, 0);
            assert!(nested.is_dir());
            drop(registry);
        });
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn sweep_keeps_service_auth_worktree_after_tmux_retirement() {
        for role in ["release_manual_service", "provider_auth_login"] {
            with_worktree(|path| {
                let child = Command::new("/bin/cat")
                    .env("AGENTDESK_TEST_PROCESS_ROLE", role)
                    .current_dir(&path)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .spawn_reaping()
                    .unwrap();
                let report = sweep(&path, Some(HashSet::new()));
                assert!(report.scanned_dirs > 0);
                assert_eq!(report.removed_dirs, 0);
                assert!(path.is_dir());
                drop(child);
            });
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn sweep_skips_deletion_when_host_owner_inventory_is_unknown() {
        with_worktree(|path| {
            let check = |owners| {
                let report = sweep(&path, owners);
                assert_eq!(report.scanned_dirs, 0);
                assert!(path.is_dir());
            };
            check(with_sessions(
                HashSet::new(),
                vec![(None, HostedLookup::Unknown("invalid".into()))],
            ));
            let rig = HerdrRig::start();
            let registry = rig.registry_on_this_thread();
            rig.show_panes(&[PANE]);
            check(probe());
            herdr_answer(&rig, Path::new("relative"), None);
            check(probe());
            drop(registry);
        });
    }
}

#[cfg(test)]
mod keep_set_query_failure_fail_closed_pg_tests {
    //! A closed pool makes every keep-set query fail; the sweep must delete nothing.
    use super::run_inner;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn closed_pool_keep_set_query_error_skips_all_deletions() {
        let pg_db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        pool.close().await;

        let tmp = tempfile::tempdir().unwrap();
        let worktrees_root = tmp.path().join("worktrees");
        // A runtime-named flat-root dir with NO owner — normally a prime orphan.
        let orphan = worktrees_root.join("claude-adk-cc-20260607-000000");
        std::fs::create_dir_all(&orphan).unwrap();

        let report = run_inner(&worktrees_root, &pool).await.unwrap();

        assert_eq!(
            report.removed_dirs, 0,
            "a keep-set query failure must suppress ALL flat-root deletions"
        );
        assert_eq!(report.managed_removed, 0);
        assert!(
            orphan.exists(),
            "the orphan must survive a keep-set query failure (fail-closed)"
        );

        pg_db.drop().await;
    }
}

#[cfg(test)]
mod fresh_provision_toctou_tests {
    //! The creation-age floor that protects just-provisioned managed worktrees.
    use super::{SweepReport, sweep_managed_root};
    use std::collections::HashSet;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fresh_managed_worktree_with_no_owner_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let managed_root = tmp.path().join("worktrees").join("agentdesk");
        let wt = managed_root.join("issue-9999-fresh");
        std::fs::create_dir_all(&wt).unwrap();

        // No owner and zero panes: only the age floor keeps this worktree.
        let kept: HashSet<String> = HashSet::new();
        let live: HashSet<String> = HashSet::new();
        let mut report = SweepReport::default();

        sweep_managed_root(&managed_root, &kept, &live, &mut report)
            .await
            .unwrap();

        assert_eq!(
            report.protected_fresh, 1,
            "a too-young managed worktree must be protected by the age floor"
        );
        assert_eq!(
            report.managed_removed, 0,
            "a freshly-provisioned managed worktree must never be removed"
        );
        assert_eq!(
            report.orphan_count, 0,
            "a protected-fresh worktree must not even be counted as an orphan"
        );
        assert!(
            wt.exists(),
            "the freshly-provisioned worktree dir must survive the sweep (TOCTOU)"
        );
    }
}
