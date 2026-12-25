//! The notice ledger format becomes mandatory before its first new entry is appended, and the
//! scheduled-fire evidence format before its first such entry.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::PoisonError;

use super::durable;

const FILE_NAME: &str = "input_notice.floor";
/// A build whose ledger reader drops `isMeta` rows refuses a scheduled fire's evidence, so the
/// deploy guard needs this floor's reader capability before it rolls back.
const SCHEDULED_FILE_NAME: &str = "scheduled_input_notice.floor";

pub(super) fn before_append(store_root: &Path, enabled: bool) -> io::Result<()> {
    if !enabled {
        return Ok(());
    }
    raise(store_root, FILE_NAME)
}

pub(super) fn before_scheduled_append(store_root: &Path) -> io::Result<()> {
    raise(store_root, SCHEDULED_FILE_NAME)
}

fn raise(store_root: &Path, file_name: &str) -> io::Result<()> {
    durable::ensure_dir(store_root)?;
    let _sealing = super::not_found(&store_root.join(file_name)).then(|| {
        super::SEALING
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    });
    durable::ensure_schema_one_floor(store_root, file_name, file_name)
}

#[cfg(test)]
mod refusal_fixture {
    use super::*;

    pub(super) fn check_both(setup: impl Fn(&Path), verify: impl Fn(&Path)) {
        let store = tempfile::tempdir().unwrap();
        let check = |file_name: &str, publish: fn(&Path) -> io::Result<()>| {
            let path = store.path().join(file_name);
            setup(&path);
            let error = publish(store.path()).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(
                error.to_string(),
                format!("{file_name} is not a regular schema-1 marker")
            );
            verify(&path);
        };
        check(FILE_NAME, |root| before_append(root, true));
        check(SCHEDULED_FILE_NAME, before_scheduled_append);
    }
}

/// Whether `channel`'s ledger under `runtime_root` already holds its frozen notice cohort, read
/// without recovering it; a missing or unreadable ledger proves nothing.
pub(crate) fn migration_recorded(runtime_root: &Path, channel: u64) -> bool {
    use super::ledger::{LedgerEntry, LedgerLine, input_notices::NoticeEntry};
    let channel_dir = runtime_root
        .join(super::STORE_DIR_NAME)
        .join(channel.to_string());
    let Ok(bytes) = fs::read(channel_dir.join(super::LEDGER_FILE)) else {
        return false;
    };
    let started = |line: &&[u8]| {
        line.windows(17)
            .any(|window| window == b"migration_started")
    };
    bytes
        .split(|byte| *byte == b'\n')
        .filter(started)
        .any(|line| {
            matches!(
                serde_json::from_slice::<LedgerLine>(line),
                Ok(LedgerLine { entry: LedgerEntry::InputNotice { entry }, .. })
                    if matches!(*entry, NoticeEntry::MigrationStarted { .. })
            )
        })
}

#[cfg(test)]
#[path = "input_notice_floor/tests.rs"]
mod tests;
