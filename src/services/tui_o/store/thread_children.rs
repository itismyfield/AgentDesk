//! Child init ordering, prepared behind the compiled capability until complete activation.

use super::{InitOrigin, Initialized, OStore, StoreError, durable};
use crate::services::session_host::surface_policy::InitScope;
use crate::services::session_host::surface_policy::VerifiedSurface;

mod child_store;
mod lifecycle;
pub use child_store::ChildStore;
pub(crate) use lifecycle::ChildLifecycle;

const FLOOR: &str = "thread_children.floor";

fn pristine_ledger(path: &std::path::Path) -> Option<()> {
    use super::ledger::{
        LedgerEntry, LedgerLine,
        input_notices::{MigrationHistory, MigrationSnapshot, NoticeEntry},
    };
    use std::{
        fs::File,
        io::{BufRead, BufReader},
    };

    let mut ledger = BufReader::new(File::open(path).ok()?);
    let mut line = Vec::new();
    let mut seen: Option<MigrationSnapshot> = None;
    loop {
        line.clear();
        if ledger.read_until(b'\n', &mut line).ok()? == 0 {
            return Some(());
        }
        if line.last() != Some(&b'\n') {
            return None;
        }
        let LedgerEntry::InputNotice { entry } =
            serde_json::from_slice::<LedgerLine>(&line).ok()?.entry
        else {
            return None;
        };
        if !matches!(entry.as_ref(), NoticeEntry::MigrationStarted { snapshot }
            if snapshot.sources.is_empty()
                && snapshot.binding_checkpoint == 0
                && matches!(snapshot.history, MigrationHistory::Fixed { lower: 0, .. })
                && *seen.get_or_insert_with(|| snapshot.clone()) == *snapshot)
        {
            return None;
        }
    }
}

impl OStore {
    pub fn pristine_child_prelaunch(&self, channel: u64, parent: u64) -> Option<Initialized> {
        use super::{
            CURSOR_DIR, ERA_FILE, INIT_FILE, LEDGER_FILE, SPOOL_DIR, rotation::CHECKPOINT_FILE,
            source_refresh,
        };
        use std::fs::{read_dir, symlink_metadata};

        let dir = self.channel_dir(channel);
        if !symlink_metadata(&self.root).ok()?.is_dir()
            || !symlink_metadata(&dir).ok()?.is_dir()
            || !symlink_metadata(self.root.join(ERA_FILE)).ok()?.is_file()
        {
            return None;
        }
        let _snapshot = source_refresh::snapshot(&dir).ok()??;
        self.read_era().ok()??;
        let mut entries = 0;
        for entry in read_dir(&dir).ok()? {
            let entry = entry.ok()?;
            let path = entry.path();
            let metadata = symlink_metadata(&path).ok()?;
            let allowed = match entry.file_name().to_str()? {
                INIT_FILE | LEDGER_FILE => metadata.is_file(),
                CURSOR_DIR | SPOOL_DIR => {
                    metadata.is_dir() && read_dir(&path).ok()?.next().is_none()
                }
                CHECKPOINT_FILE => {
                    if !metadata.is_file() || self.peek_binding_checkpoint(channel).ok()? != Some(0)
                    {
                        return None;
                    }
                    continue;
                }
                _ => false,
            };
            if !allowed {
                return None;
            }
            entries += 1;
        }
        if entries != 4 {
            return None;
        }
        let init = self.read_init(channel).ok()??;
        (init.policy_parent == Some(parent)
            && init.sources.is_empty()
            && init.initial_anchor == 0
            && init.initial_binding_seq == Some(0)
            && self.read_init_origin(channel).ok()? == InitOrigin::Fresh
            && pristine_ledger(&dir.join(LEDGER_FILE)).is_some())
        .then_some(init)
    }

    pub(super) fn init_channel_checked(
        &self,
        init: &Initialized,
        origin: InitOrigin,
        scope: &InitScope,
        verified: Option<&VerifiedSurface>,
        enabled: bool,
    ) -> Result<(), StoreError> {
        let outside = !scope.configured(init.channel);
        let reject = |why: &str| StoreError::Rejected(why.into());
        if outside {
            let parent = init
                .policy_parent
                .ok_or_else(|| reject("unconfigured channel requires policy_parent"))?;
            if !enabled
                || !verified.is_some_and(|surface| {
                    surface.matches(init.channel, parent, scope.kind(parent))
                })
            {
                return Err(reject(
                    "child output requires verified surface and complete activation",
                ));
            }
            durable::ensure_schema_one_floor(&self.root, FLOOR, "child floor")?;
        } else if init.policy_parent.is_some() {
            return Err(reject(
                "policy_parent requires an unconfigured verified child",
            ));
        }
        self.publish_init(init, origin)
    }
}

// Test seam for the child init tests mounted in the root test host.
#[cfg(any(test, feature = "test-support"))]
impl OStore {
    pub fn init_channel_checked_for_test(
        &self,
        init: &Initialized,
        origin: InitOrigin,
        scope: &InitScope,
        verified: Option<&VerifiedSurface>,
        enabled: bool,
    ) -> Result<(), StoreError> {
        self.init_channel_checked(init, origin, scope, verified, enabled)
    }
}

#[cfg(test)]
mod retirement_tests;

#[cfg(any(test, feature = "test-support"))]
impl OStore {
    fn fixture_scope(channels: &[u64]) -> std::sync::Arc<InitScope> {
        std::sync::Arc::new(InitScope::fixture(channels))
    }

    pub fn init_fixture_channel(&self, init: &Initialized) -> Result<(), StoreError> {
        self.init_channel(init, &Self::fixture_scope(&[init.channel]))
    }

    pub fn init_fixture_channel_as(
        &self,
        init: &Initialized,
        origin: InitOrigin,
    ) -> Result<(), StoreError> {
        self.init_channel_as(init, origin, &Self::fixture_scope(&[init.channel]))
    }

    pub fn begin_fixture_era_as(
        &self,
        init: &Initialized,
        origin: InitOrigin,
    ) -> Result<(), StoreError> {
        self.begin_era_as(init, origin, &Self::fixture_scope(&[init.channel]), None)
    }

    pub fn begin_fixture_era(
        &self,
        channels: &[u64],
        at: chrono::DateTime<chrono::Utc>,
        init_for: impl FnMut(u64) -> Result<Initialized, StoreError>,
    ) -> Result<super::OEra, StoreError> {
        self.begin_era(channels, at, &Self::fixture_scope(channels), init_for)
    }
}
