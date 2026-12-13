//! The single boot owner of loader-verdict row retirement. Event payloads keep
//! the loader's site strings so existing analysis queries still match.

use super::*;
use std::collections::BTreeSet;
use std::time::{Duration, SystemTime};

pub(in crate::services::discord) mod recorded_recovery;
use recorded_recovery::RecordedVerdict;

const ORPHAN_SIDECAR_RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Counts from one reaper pass; `already_ran` marks a caller that waited on
/// another bot's pass for the same provider.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BootReapReport {
    pub(super) already_ran: bool,
    pub(super) kept: usize,
    pub(super) refused: usize,
    pub(super) changed: usize,
    pub(super) missing: usize,
    pub(super) incomplete: usize,
    pub(super) reaped_stale: usize,
    pub(super) reaped_provider_mismatch: usize,
    pub(super) reaped_malformed: usize,
    pub(super) reaped_orphan_sidecars: usize,
    pub(super) max_reaped_age_secs: Option<u64>,
}

#[cfg(unix)]
impl BootReapReport {
    pub fn native_preparation_complete(&self) -> bool {
        self.incomplete == 0
    }
}

/// Per-provider completion gate: the first caller starts the reaper and every
/// later caller waits for that run, so none reaches a mint surface before it.
/// The pass is spawned outside any caller, so a cancelled caller cannot restart it.
#[derive(Default)]
pub(super) struct BootReapOnce {
    passes: std::sync::Mutex<HashMap<String, tokio::sync::watch::Receiver<Option<BootReapReport>>>>,
}

impl BootReapOnce {
    pub(super) async fn run_once(
        &self,
        provider: &ProviderKind,
        reap: impl FnOnce() -> BootReapReport + Send + 'static,
    ) -> BootReapReport {
        let (mut pass, already_ran) = {
            let mut passes = self.passes.lock().unwrap_or_else(|p| p.into_inner());
            match passes.entry(provider.as_str().to_string()) {
                std::collections::hash_map::Entry::Occupied(pass) => (pass.get().clone(), true),
                std::collections::hash_map::Entry::Vacant(slot) => {
                    #[cfg(any(test, feature = "test-support"))]
                    super::super::store::boot_observation::reserved();
                    let (done, pass) = tokio::sync::watch::channel(None);
                    tokio::task::spawn_blocking(move || done.send_replace(Some(reap())));
                    (slot.insert(pass).clone(), false)
                }
            }
        };
        let mut report = match pass.wait_for(Option::is_some).await {
            Ok(report) => report.clone().unwrap_or_default(),
            Err(_) => {
                tracing::warn!("inflight boot reaper failed; rows left in place");
                BootReapReport::default()
            }
        };
        report.already_ran = already_ran;
        report
    }
}

pub(super) enum BootPreparation {
    Unconfigured,
    Failed,
}

async fn prepare_before_reap(
    provider: &ProviderKind,
    pg_pool: Option<&sqlx::PgPool>,
) -> BootPreparation {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(latch) = super::super::store::boot_observation::preparing() {
        let _ = latch.await;
    }
    if let Err(error) = recorded_recovery::discover_before_reap(pg_pool, provider).await {
        tracing::warn!(provider = provider.as_str(), %error, "recorded ACP discovery failed; rows preserved");
        return BootPreparation::Failed;
    }
    BootPreparation::Unconfigured
}

static ONCE: std::sync::OnceLock<BootReapOnce> = std::sync::OnceLock::new();

#[cfg(unix)]
pub(in crate::services::discord) async fn reap_for_activated_native(
    provider: &ProviderKind,
    pg_pool: Option<sqlx::PgPool>,
    protected: BTreeSet<u64>,
) -> BootReapReport {
    let prepare = prepare_before_reap(provider, pg_pool.as_ref());
    reap_boot_pass(
        ONCE.get_or_init(BootReapOnce::default),
        provider,
        pg_pool.clone(),
        prepare,
        protected,
    )
    .await
}

pub async fn reap_inflight_rows_at_boot_blocking(
    provider: &ProviderKind,
    pg_pool: Option<sqlx::PgPool>,
) -> BootReapReport {
    let guard = ONCE.get_or_init(BootReapOnce::default);
    reap_inflight_rows_at_boot_with_guard(guard, provider, pg_pool).await
}

pub(super) async fn reap_inflight_rows_at_boot_with_guard(
    guard: &BootReapOnce,
    provider: &ProviderKind,
    pg_pool: Option<sqlx::PgPool>,
) -> BootReapReport {
    let prepare = prepare_before_reap(provider, pg_pool.as_ref());
    reap_inflight_rows_after_preparation(guard, provider, pg_pool.clone(), prepare).await
}

/// Every caller settles boot preparation before it may reserve the provider's pass;
/// the first caller of that pass also starts its custody notice pass.
pub(super) async fn reap_inflight_rows_after_preparation(
    guard: &BootReapOnce,
    provider: &ProviderKind,
    pg_pool: Option<sqlx::PgPool>,
    prepare: impl std::future::Future<Output = BootPreparation>,
) -> BootReapReport {
    reap_boot_pass(guard, provider, pg_pool, prepare, BTreeSet::new()).await
}

async fn reap_boot_pass(
    guard: &BootReapOnce,
    provider: &ProviderKind,
    pg_pool: Option<sqlx::PgPool>,
    prepare: impl std::future::Future<Output = BootPreparation>,
    protected: BTreeSet<u64>,
) -> BootReapReport {
    if matches!(prepare.await, BootPreparation::Failed) {
        return BootReapReport {
            incomplete: 1,
            ..Default::default()
        };
    }
    let owned = provider.clone();
    let excluded = protected.clone();
    let reap = move || {
        inflight_runtime_root()
            .inspect(|root| super::boot_custody::preserve_except(root, &owned, &excluded))
            .map(|root| reap_inflight_rows_except(&root, &owned, &excluded))
            .unwrap_or_default()
    };
    let report = guard.run_once(provider, reap).await;
    if !report.already_ran {
        super::custody_notice::spawn_boot_custody_notice_except(provider, pg_pool, protected);
    }
    let provider = provider.as_str();
    tracing::info!(
        provider,
        already_ran = report.already_ran,
        "inflight boot reaper settled"
    );
    report
}

/// The episode, turn and write generation first read without the lock are
/// still the row now held under it.
fn same_snapshot(unlocked: &InflightTurnState, locked: &InflightTurnState) -> bool {
    InflightEpisodePin::from_state(unlocked).matches_state(locked)
        && InflightTurnIdentity::from_state(unlocked).matches_state(locked)
        && locked.save_generation == unlocked.save_generation
        && locked.updated_at == unlocked.updated_at
}

fn reap_orphan_sidecar(path: &Path, cutoff: SystemTime) -> bool {
    let row = path.with_extension("");
    if row.extension().and_then(|ext| ext.to_str()) != Some("json") {
        return false;
    }
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    if !metadata.is_file() || !metadata.modified().is_ok_and(|mtime| mtime < cutoff) {
        return false;
    }

    let mut options = fs::OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let Ok(handle) = options.open(path).and_then(same_file::Handle::from_file) else {
        return false;
    };
    let file = handle.as_file();
    if file.try_lock().is_err() {
        return false;
    }

    // Recheck under the lock. Inflight lock acquirers must also revalidate
    // their handle after locking in case they opened it before the unlink.
    file.metadata()
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|mtime| mtime < cutoff)
        && same_file::Handle::from_path(path).is_ok_and(|current| current == handle)
        && matches!(fs::symlink_metadata(row), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
        && fs::remove_file(path).is_ok()
}

pub(super) fn reap_inflight_rows_at_boot_in_root(
    root: &Path,
    provider: &ProviderKind,
) -> BootReapReport {
    reap_inflight_rows_except(root, provider, &BTreeSet::new())
}

fn reap_inflight_rows_except(
    root: &Path,
    provider: &ProviderKind,
    protected: &BTreeSet<u64>,
) -> BootReapReport {
    let mut report = BootReapReport::default();
    let Ok(entries) = fs::read_dir(inflight_provider_dir(root, provider)) else {
        return report;
    };
    let cutoff = SystemTime::now() - ORPHAN_SIDECAR_RETENTION;
    let mut rows = Vec::new();
    // Check sidecars before retiring any paired JSON rows during this pass.
    for path in entries.flatten().map(|entry| entry.path()) {
        let row = if path
            .extension()
            .is_some_and(|extension| extension == "lock")
        {
            path.with_extension("")
        } else {
            path.clone()
        };
        if protected.contains(&channel_id_from_path(&row)) {
            continue;
        }
        match path.extension().and_then(|ext| ext.to_str()) {
            Some("json") => rows.push(path),
            Some("lock") => {
                report.reaped_orphan_sidecars += usize::from(reap_orphan_sidecar(&path, cutoff));
            }
            _ => {}
        }
    }
    let allocation = crate::services::discord::runtime_store::process_generation_binding();
    for path in rows {
        let age_secs = inflight_age_secs_for_path(&path);
        let (label, unchanged, locked, _lock, stale) =
            match classify_inflight_row(&path, provider, allocation) {
                RowVerdict::Keep(..) => {
                    report.kept += 1;
                    continue;
                }
                RowVerdict::Skip(incomplete) => {
                    *if incomplete {
                        &mut report.incomplete
                    } else {
                        &mut report.missing
                    } += 1;
                    continue;
                }
                RowVerdict::KeepGateRefused(state, _lock) => {
                    record_loader_generation_gate(&state, allocation, &path);
                    report.refused += 1;
                    continue;
                }
                RowVerdict::HideStale(reason, unlocked, locked, lock) => {
                    let unchanged = same_snapshot(&unlocked, &locked);
                    (
                        "load_inflight_states_from_root_stale",
                        unchanged,
                        Some(locked),
                        lock,
                        Some(reason),
                    )
                }
                RowVerdict::HideForeign(label, unlocked, locked, lock) => (
                    label,
                    same_snapshot(&unlocked, &locked),
                    Some(locked),
                    lock,
                    None,
                ),
                RowVerdict::HideMalformed(unlocked, locked, lock) => (
                    "load_inflight_states_from_root_malformed",
                    unlocked == locked,
                    None,
                    lock,
                    None,
                ),
            };
        // The verdict's lock is still held: revalidate, then retire under it.
        if !unchanged {
            report.changed += 1;
            continue;
        }
        let recorded = stale.as_ref().and(locked.as_ref());
        match recorded.map(|row| recorded_recovery::verdict(root, provider, row)) {
            Some(RecordedVerdict::Preserve) => {
                report.kept += 1;
                continue;
            }
            Some(RecordedVerdict::Hold) => {
                report.incomplete += 1;
                continue;
            }
            Some(RecordedVerdict::Existing) | None => {}
        }
        if let (Some(reason), Some(locked)) = (&stale, &locked) {
            emit_loader_generation_gate_allowed(provider, locked, allocation, &path);
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!("  [{ts}] ⚠ {reason}: {}", path.display());
        }
        let channel_id = locked
            .as_ref()
            .map_or(channel_id_from_path(&path), |row| row.channel_id);
        let user_msg_id = locked.as_ref().map_or(0, |row| row.user_msg_id);
        let generation = allocation.generation;
        log_loader_inflight_remove(
            provider,
            channel_id,
            user_msg_id,
            label,
            &path,
            locked.as_ref(),
            generation,
        );
        #[cfg(any(test, feature = "test-support"))]
        super::super::store::boot_observation::attempt(
            &path,
            super::super::store::boot_observation::Attempt::Unlink,
        );
        if crate::services::discord::inflight::row_removed::unlink(&path, || fs::remove_file(&path))
            .is_ok()
        {
            *match (&stale, &locked) {
                (Some(_), _) => &mut report.reaped_stale,
                (None, Some(_)) => &mut report.reaped_provider_mismatch,
                (None, None) => &mut report.reaped_malformed,
            } += 1;
            report.max_reaped_age_secs = report.max_reaped_age_secs.max(age_secs);
        }
    }
    tracing::info!(
        provider = %provider.as_str(),
        kept = report.kept,
        refused = report.refused,
        changed = report.changed,
        missing = report.missing,
        incomplete = report.incomplete,
        reaped_stale = report.reaped_stale,
        reaped_provider_mismatch = report.reaped_provider_mismatch,
        reaped_malformed = report.reaped_malformed,
        reaped_orphan_sidecars = report.reaped_orphan_sidecars,
        max_reaped_age_secs = ?report.max_reaped_age_secs,
        "inflight boot reaper"
    );
    report
}
