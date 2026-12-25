#[cfg(any(test, feature = "test-support"))]
use std::collections::HashSet;
use std::fs;
use std::path::Path;

use crate::services::discord::runtime_store;
pub use crate::services::discord::runtime_store::completed_turn_ledger_model::{
    CompletedTurnLedger, MergedAlias, ledger_path, read_ledger, read_ledger_at,
};
use crate::services::provider::ProviderKind;

const LEDGER_RETENTION_MS: u64 = 48 * 60 * 60 * 1000;

const ALIAS_CAP: usize = 64;

/// The set of settled inbound `user_msg_id`s for `(provider, channel_id)`. Empty
/// when the ledger is absent/malformed (conservative — an unreadable ledger
/// suppresses NOTHING, so a real message is never wrongly treated as settled).
/// Production scans read through `catch_up::settled_ledger_consult`, which
/// needs the same read for the restart arm; this is the plain set for tests.
#[cfg(any(test, feature = "test-support"))]
pub fn settled_user_msg_ids(provider: &ProviderKind, channel_id: u64) -> HashSet<u64> {
    read_ledger(provider, channel_id)
        .map(|ledger| ledger.settled_ids())
        .unwrap_or_default()
}

fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn prune_ledger(ledger: &mut CompletedTurnLedger, now_ms: u64) {
    ledger
        .cancelled_at_ms
        .retain(|_, at| now_ms.saturating_sub(*at) <= LEDGER_RETENTION_MS);
    if ledger.merged_aliases.len() > ALIAS_CAP {
        ledger
            .merged_aliases
            .drain(0..ledger.merged_aliases.len() - ALIAS_CAP);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParentSync {
    Flushed,
    Unflushed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Publication {
    Skipped,
    Published(ParentSync),
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
enum PublishError {
    #[error("write failed: {0}")]
    WriteFailed(String),
    #[error("parent sync failed after publication: {0}")]
    ParentSyncFailed(String),
}

/// The ledger write a log line reports, with the id that names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LedgerOperation {
    MergedAlias { primary: u64 },
}

/// Logs what a publication left behind: failures as warnings, an unflushed one at debug.
fn log_publish_outcome(
    outcome: Result<Publication, PublishError>,
    provider: &ProviderKind,
    channel_id: u64,
    operation: LedgerOperation,
) {
    let provider = provider.as_str();
    let (error, published, message) = match outcome {
        Ok(Publication::Published(ParentSync::Unflushed)) => {
            return tracing::debug!(
                provider, channel_id, operation = ?operation, published = true,
                "completed-turn ledger published without a directory flush (durability unconfirmed)"
            );
        }
        Ok(_) => return,
        Err(PublishError::ParentSyncFailed(error)) => (
            error,
            true,
            "completed-turn ledger published; parent sync failed (best-effort durability unconfirmed)",
        ),
        Err(PublishError::WriteFailed(error)) => (
            error,
            false,
            "completed-turn ledger write failed (best-effort; settlement evidence unavailable)",
        ),
    };
    match operation {
        LedgerOperation::MergedAlias { primary } => tracing::warn!(
            provider, channel_id, primary, operation = "merged_alias", issue = "#6035",
            error = %error, published, "{message}"
        ),
    }
}

pub fn settle_without_turn(
    provider: &ProviderKind,
    channel: u64,
    ids: impl Iterator<Item = u64>,
) -> Result<(), String> {
    let mut ids = ids.peekable();
    if ids.peek().is_none() {
        return Ok(());
    }
    let path = ledger_path(provider, channel).ok_or("settlement ledger path unavailable")?;
    let now = now_epoch_ms();
    mutate_at(&path, now, |ledger| {
        ledger.cancelled_at_ms.extend(ids.map(|id| (id, now)));
    })
    .map(|_| ())
    .map_err(|error| error.to_string())
}

fn mutate_at(
    path: &Path,
    now_ms: u64,
    mutate: impl FnOnce(&mut CompletedTurnLedger),
) -> Result<Publication, PublishError> {
    mutate_at_with_sync(
        path,
        now_ms,
        mutate,
        runtime_store::fsync_parent_and_ancestors,
        runtime_store::PARENT_DIR_FSYNC_FLUSHES,
    )
}

fn mutate_at_with_sync(
    path: &Path,
    now_ms: u64,
    mutate: impl FnOnce(&mut CompletedTurnLedger),
    sync: impl FnOnce(&Path) -> std::io::Result<()>,
    flushes: bool,
) -> Result<Publication, PublishError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| PublishError::WriteFailed(e.to_string()))?;
    }
    let _lock =
        runtime_store::record_lock::lock_record_path(path).map_err(PublishError::WriteFailed)?;
    let mut ledger = read_ledger_at(path).unwrap_or_default();
    mutate(&mut ledger);
    prune_ledger(&mut ledger, now_ms);
    let data = serde_json::to_string_pretty(&ledger)
        .map_err(|e| PublishError::WriteFailed(e.to_string()))?;
    runtime_store::atomic_write(path, &data).map_err(PublishError::WriteFailed)?;
    // The rename is already visible; a parent-sync failure must never retry the write.
    sync(path).map_err(|error| PublishError::ParentSyncFailed(error.to_string()))?;
    Ok(Publication::Published(if flushes {
        ParentSync::Flushed
    } else {
        ParentSync::Unflushed
    }))
}

fn record_alias_at(
    path: &Path,
    primary: u64,
    turn_nonce: &str,
    absorbed: &[u64],
    claimed_at_epoch_ms: u64,
) -> Result<Publication, PublishError> {
    let absorbed: Vec<u64> = absorbed
        .iter()
        .copied()
        .filter(|id| *id != 0 && *id != primary)
        .collect();
    if primary == 0 || turn_nonce.is_empty() || absorbed.is_empty() {
        return Ok(Publication::Skipped);
    }
    mutate_at(path, claimed_at_epoch_ms, |ledger| {
        ledger
            .merged_aliases
            .retain(|alias| alias.primary != primary || alias.turn_nonce != turn_nonce);
        ledger.merged_aliases.push(MergedAlias {
            primary,
            turn_nonce: turn_nonce.to_owned(),
            absorbed,
            claimed_at_epoch_ms,
        });
    })
}

pub fn record_merged_alias(
    provider: &ProviderKind,
    channel_id: u64,
    primary: u64,
    turn_nonce: &str,
    absorbed: &[u64],
) {
    let Some(path) = ledger_path(provider, channel_id) else {
        return;
    };
    let outcome = record_alias_at(&path, primary, turn_nonce, absorbed, now_epoch_ms());
    log_publish_outcome(
        outcome,
        provider,
        channel_id,
        LedgerOperation::MergedAlias { primary },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Capture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn capture_logs(run: impl FnOnce()) -> String {
        let buffer = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let output = buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(move || Capture(output.clone()))
            .finish();
        crate::logging::test_capture::pin_callsite_interest();
        tracing::subscriber::with_default(subscriber, run);
        let bytes = buffer.lock().unwrap_or_else(|e| e.into_inner()).clone();
        String::from_utf8(bytes).unwrap()
    }

    fn alias(primary: u64, turn_nonce: &str, absorbed: u64, claimed_at: u64) -> MergedAlias {
        MergedAlias {
            primary,
            turn_nonce: turn_nonce.to_owned(),
            absorbed: vec![absorbed],
            claimed_at_epoch_ms: claimed_at,
        }
    }

    #[test]
    fn parent_sync_observes_published_append_exactly_once() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("codex/5166.json");
        let mut syncs = 0;
        let result = mutate_at_with_sync(
            &path,
            1_000,
            |ledger| {
                ledger.cancelled_at_ms.insert(7_001, 1_000);
            },
            |published| {
                syncs += 1;
                assert_eq!(published, path);
                let ledger = read_ledger_at(published);
                assert!(ledger.is_some(), "rename must precede parent sync");
                assert_eq!(
                    ledger.unwrap().cancelled_at_ms,
                    std::collections::HashMap::from([(7_001, 1_000)])
                );
                Ok(())
            },
            true,
        )
        .unwrap();
        assert_eq!(syncs, 1, "successful publication must sync its parent once");
        assert_eq!(result, Publication::Published(ParentSync::Flushed));
    }

    #[test]
    fn parent_sync_failure_keeps_the_published_entry() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("5166.json");
        let mut retry_fault = None;
        let mut syncs = 0;
        let logs = capture_logs(|| {
            let error = mutate_at_with_sync(
                &path,
                1_000,
                |ledger| {
                    ledger.cancelled_at_ms.insert(7_001, 1_000);
                },
                |published| {
                    syncs += 1;
                    retry_fault = Some(runtime_store::rename_fault::Armed::new(published));
                    Err(std::io::Error::other("injected parent sync failure"))
                },
                true,
            )
            .unwrap_err();
            assert_eq!(
                error,
                PublishError::ParentSyncFailed("injected parent sync failure".into())
            );
            let operation = LedgerOperation::MergedAlias { primary: 7_001 };
            log_publish_outcome(Err(error), &ProviderKind::Codex, 5166, operation);
        });
        assert_eq!(syncs, 1);
        assert_eq!(
            retry_fault.unwrap().evidence().0,
            0,
            "a visible cancellation must never be rewritten after a sync failure"
        );
        assert_eq!(
            read_ledger_at(&path).unwrap().cancelled_at_ms,
            std::collections::HashMap::from([(7_001, 1_000)])
        );
        assert!(
            logs.contains("best-effort durability unconfirmed"),
            "{logs}"
        );
        assert!(logs.contains("published=true"), "{logs}");
        assert!(logs.contains("operation=\"merged_alias\""), "{logs}");
        assert!(!logs.contains("ledger write failed"), "{logs}");
        assert!(!logs.contains("delivery failed"), "{logs}");
        assert!(!logs.contains("settlement evidence unavailable"), "{logs}");
    }

    #[test]
    fn prune_drops_entries_past_the_retention_window() {
        let now = 100 * LEDGER_RETENTION_MS;
        let mut ledger = CompletedTurnLedger::default();
        ledger
            .cancelled_at_ms
            .extend([(1, now - LEDGER_RETENTION_MS - 1), (2, now - 10)]);
        prune_ledger(&mut ledger, now);
        assert_eq!(
            ledger.cancelled_at_ms,
            std::collections::HashMap::from([(2, now - 10)])
        );
    }

    const P: u64 = 6_035_200;
    const H: u64 = 6_035_100;

    #[test]
    fn alias_settles_only_with_the_same_episode_entry_6035() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("6035.json");
        std::fs::write(
            &path,
            format!(r#"{{"entries":[{{"user_msg_id":{P},"committed_at_epoch_ms":1,"turn_nonce":"n2"}}],"cancelled_at_ms":{{"9":1}}}}"#),
        ).unwrap();
        record_alias_at(&path, P, "n2", &[H, P, 0], 1_000).unwrap();
        let ledger = read_ledger_at(&path).unwrap();
        assert_eq!(ledger.merged_aliases, vec![alias(P, "n2", H, 1_000)]);
        assert_eq!(ledger.absorbed_by_episode(P, "n2"), vec![H]);
        assert!(ledger.absorbed_by_episode(P, "n1").is_empty());
        assert_eq!(ledger.settled_ids(), HashSet::from([9]));
        assert!(
            serde_json::from_str::<serde_json::Value>(&fs::read_to_string(&path).unwrap())
                .unwrap()
                .get("entries")
                .is_none()
        );
    }

    #[test]
    fn none_nonce_never_joins_t_s4_6035() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("6035.json");
        record_alias_at(&path, P, "n", &[H], 2).unwrap();
        record_alias_at(&path, P, "", &[H], 4).unwrap();
        let ledger = read_ledger_at(&path).unwrap();
        assert_eq!(ledger.merged_aliases, vec![alias(P, "n", H, 2)]);
        assert!(ledger.settled_ids().is_empty());
    }

    #[test]
    fn prune_only_removes_evidence_t_s6_6035() {
        let now = 10 * LEDGER_RETENTION_MS;
        let mut ledger = CompletedTurnLedger::default();
        for i in 0..=ALIAS_CAP as u64 {
            ledger
                .merged_aliases
                .push(alias(100 + i, "n", 1_000 + i, now - 100 + i));
        }
        ledger
            .cancelled_at_ms
            .extend([(1, now - LEDGER_RETENTION_MS - 1), (2, now - 1)]);
        let before = ledger.settled_ids();
        prune_ledger(&mut ledger, now);
        assert!(ledger.settled_ids().is_subset(&before));
        assert_eq!(ledger.settled_ids(), HashSet::from([2]));
        let primaries: Vec<u64> = ledger.merged_aliases.iter().map(|a| a.primary).collect();
        assert_eq!(
            primaries,
            (101..=100 + ALIAS_CAP as u64).collect::<Vec<_>>()
        );
    }

    #[test]
    fn active_rowless_alias_survives_a_backwards_clock_at_cap_6035() {
        let now = 10 * LEDGER_RETENTION_MS;
        let mut ledger = CompletedTurnLedger::default();
        for i in 0..ALIAS_CAP as u64 {
            ledger
                .merged_aliases
                .push(alias(100 + i, "n", 1_000 + i, now - 100 + i));
        }
        ledger
            .merged_aliases
            .push(alias(P, "active", H, now - 10_000));
        prune_ledger(&mut ledger, now);
        let primaries: Vec<u64> = ledger.merged_aliases.iter().map(|a| a.primary).collect();
        let expected: Vec<u64> = (101..100 + ALIAS_CAP as u64).chain([P]).collect();
        assert_eq!(primaries, expected, "first-inserted evicted, active kept");
    }
}
