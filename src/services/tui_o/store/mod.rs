//! Persistent state of the O writer under `<runtime_root>/o_store`: once-written `init` and
//! `o_era`, the delivery ledger, and the raw spool with cursors. Damage halts; it never re-inits.

pub mod agy_delivery;
pub mod agy_spool;
pub(crate) mod anchor_bindings;
pub mod cleanup_witness;
pub mod clear_end;
#[cfg(unix)]
pub mod codex_end;
pub mod codex_provenance;
#[cfg(unix)]
pub mod delivery_evidence;
mod durable;
pub(crate) use durable::unlink_synced;
#[cfg(unix)]
pub(crate) use durable::{append_file_synced, replace_private};
pub(crate) mod input_notice_floor;
pub mod ledger;
pub mod restart_end;
pub mod restart_notice;
pub mod rotation;
mod source_refresh;
pub mod spool;
pub mod thread_children;
pub mod tool_card_switch;
pub(crate) mod wake;
pub use wake::wake as wake_writer;

#[cfg(all(test, unix))]
mod input_notice_store_tests;

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::shadow::SourceId;
use crate::domain::file_sync::PARENT_DIR_FSYNC_FLUSHES;
use crate::services::session_host::surface_policy::InitScope;
use ledger::{LedgerEntry, LedgerState, Unsent};

#[cfg(any(test, feature = "test-support"))]
pub use durable::fault;

pub const STORE_DIR_NAME: &str = "o_store";
pub const ERA_FILE: &str = "o_era";
pub const INIT_FILE: &str = "init";
pub const LEDGER_FILE: &str = "ledger.jsonl";
pub const SPOOL_DIR: &str = "spool";
pub const CURSOR_DIR: &str = "cursor";

/// Derived per channel from its boot ownership, never read from config; no store is created unless
/// enabled.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoreConfig {
    pub enabled: bool,
}

/// A source bound at the switch; its cursor starts at `delivery_start` with that prefix hash.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitSource {
    pub source_id: SourceId,
    pub delivery_start: u64,
    pub prefix_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Initialized {
    pub channel: u64,
    pub sources: Vec<InitSource>,
    pub initial_anchor: u64,
    pub build_digest: String,
    pub at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_parent: Option<u64>,
    /// A prelaunch init's settled binding prefix: O applies only binds past this seq.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_binding_seq: Option<u64>,
}

impl Initialized {
    /// Where binding replay starts: the checkpoint, else a prelaunch init's settled prefix.
    pub fn binding_floor(&self, checkpoint: Option<u64>) -> Option<u64> {
        checkpoint.or(self.initial_binding_seq)
    }
}

/// How a channel's `init` came to be, kept beside its fields; one written without it is `Fresh`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InitOrigin {
    #[default]
    Fresh,
    /// A Codex takeover of the rollout Legacy was running, whose turn turn mode waits for.
    LateCodexTakeover,
    /// A Claude takeover of a transcript bound before its first output; turn mode waits for that
    /// execution to end.
    LateClaudeTakeover,
    ExternalAdopted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OEra {
    pub switch_at: DateTime<Utc>,
    pub initial_channels: Vec<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HaltReason {
    StoreDamage,
    SpoolGap,
    SpoolTailMismatch,
}

/// The channel's O output stops and alarms from the first occurrence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Halt {
    pub reason: HaltReason,
    pub detail: String,
    /// The I/O error behind the halt, so a caller can tell a passing condition from damage.
    pub io: Option<io::ErrorKind>,
}

/// I/O errors a later attempt may not meet: no space, or a call that was interrupted or would block.
pub fn transient_io(kind: io::ErrorKind) -> bool {
    use io::ErrorKind::{Interrupted, QuotaExceeded, StorageFull, WouldBlock};
    matches!(kind, StorageFull | QuotaExceeded | Interrupted | WouldBlock)
}

#[derive(Debug)]
pub enum StoreError {
    Io(io::Error),
    Halt(Halt),
    /// The channel spool is at its cap; the caller pauses the source and alarms.
    SpoolFull,
    /// An API precondition failed; nothing was written.
    Rejected(String),
}

impl StoreError {
    pub(super) fn halt(reason: HaltReason, detail: String) -> Self {
        Self::Halt(Halt {
            reason,
            detail,
            io: None,
        })
    }

    pub(in crate::services::tui_o) fn would_block(&self) -> bool {
        matches!(self, Self::Io(error) if error.kind() == io::ErrorKind::WouldBlock)
    }
}

impl From<io::Error> for StoreError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for StoreError {
    fn from(error: serde_json::Error) -> Self {
        Self::Rejected(format!("encode: {error}"))
    }
}

impl From<StoreError> for Halt {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Halt(halt) => halt,
            other => Self {
                reason: HaltReason::StoreDamage,
                io: match &other {
                    StoreError::Io(error) => Some(error.kind()),
                    _ => None,
                },
                detail: format!("{other:?}"),
            },
        }
    }
}

pub(super) fn damage(detail: impl Into<String>) -> StoreError {
    StoreError::halt(HaltReason::StoreDamage, detail.into())
}

/// Whether no store of `channel` was ever laid out under `runtime_root`: only a `NotFound` counts,
/// since no production path removes a channel directory once made.
pub fn no_channel_store(runtime_root: &Path, channel: u64) -> bool {
    not_found(&runtime_root.join(STORE_DIR_NAME).join(channel.to_string()))
}

fn not_found(path: &Path) -> bool {
    let entry = std::fs::symlink_metadata(path);
    matches!(entry, Err(error) if error.kind() == io::ErrorKind::NotFound)
}

/// Serializes a first activation's init and era seal with an open that finishes an interrupted one.
static SEALING: Mutex<()> = Mutex::new(());

/// `<runtime_root>/o_store`; the enabled flag is the only way to obtain one.
pub struct OStore {
    root: PathBuf,
}

impl OStore {
    pub fn open_if_enabled(config: &StoreConfig, runtime_root: &Path) -> io::Result<Option<Self>> {
        Self::open_for_writer(config, runtime_root, |_| true)
    }

    /// Writer recovery can exclude an isolated channel from repairing an unsealed era.
    pub(crate) fn open_for_writer(
        config: &StoreConfig,
        runtime_root: &Path,
        can_seal: impl FnOnce(u64) -> bool,
    ) -> io::Result<Option<Self>> {
        Self::open_checked(config, runtime_root, PARENT_DIR_FSYNC_FLUSHES, can_seal)
    }

    /// Refuses to enable where a directory fsync is a no-op: names and cursors would not be durable.
    fn open_checked(
        config: &StoreConfig,
        runtime_root: &Path,
        dir_fsync_flushes: bool,
        can_seal: impl FnOnce(u64) -> bool,
    ) -> io::Result<Option<Self>> {
        if !config.enabled {
            return Ok(None);
        }
        if !dir_fsync_flushes {
            let detail = "o_store needs a directory fsync this platform does not provide";
            return Err(io::Error::new(io::ErrorKind::Unsupported, detail));
        }
        let root = runtime_root.join(STORE_DIR_NAME);
        durable::ensure_dir(&root)?;
        durable::sweep_tmp(&root)?;
        let store = Self { root };
        store.seal_interrupted_takeover(can_seal);
        Ok(Some(store))
    }

    /// Seals the era a late takeover's or a prelaunch's `begin_era_as` left unsealed: only when its
    /// `init` is the store's sole one and the channel recovers under that era. Else it holds.
    fn seal_interrupted_takeover(&self, can_seal: impl FnOnce(u64) -> bool) {
        let _sealing = SEALING.lock().unwrap_or_else(PoisonError::into_inner);
        let Ok(None) = self.read_era() else { return };
        let Ok(channels) = self.channels_with_init() else {
            return;
        };
        let [channel] = channels.into_iter().collect::<Vec<_>>()[..] else {
            return;
        };
        if !can_seal(channel) {
            return;
        }
        let origin = self.read_init_origin(channel);
        let Ok(Some(init)) = self.read_init(channel) else {
            return;
        };
        // Only a prelaunch init with a floor and no output yet, every source from byte 0, seals as
        // Fresh; any other Fresh init holds.
        let empty = init.sources.iter().all(|source| source.delivery_start == 0);
        let prelaunch = init.initial_binding_seq.is_some() && empty;
        match origin {
            Ok(
                InitOrigin::LateCodexTakeover
                | InitOrigin::LateClaudeTakeover
                | InitOrigin::ExternalAdopted,
            ) => {}
            Ok(InitOrigin::Fresh) if prelaunch => {}
            _ => return,
        }
        let era = OEra {
            switch_at: init.at,
            initial_channels: vec![channel],
        };
        let sealed = match self.open_channel(&era, channel) {
            Ok(Some(_)) => self.seal(&era),
            Ok(None) => Err(damage("init vanished")),
            Err(halt) => Err(StoreError::Halt(halt)),
        };
        match sealed {
            Ok(()) => tracing::warn!(channel, "[tui_o] sealed the era a takeover left unsealed"),
            Err(error) => {
                tracing::warn!(channel, ?error, "[tui_o] a takeover init stays without era")
            }
        }
    }

    fn seal(&self, era: &OEra) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec(era)?;
        Ok(durable::create_once(&self.root.join(ERA_FILE), &bytes)?)
    }

    /// The store as an operator tool reads it: nothing is created or swept.
    pub fn existing(runtime_root: &Path) -> Option<Self> {
        let root = runtime_root.join(STORE_DIR_NAME);
        root.is_dir().then_some(Self { root })
    }

    fn channel_dir(&self, channel: u64) -> PathBuf {
        self.root.join(channel.to_string())
    }

    /// Whether anything of the channel's store may exist, even without its `init`; an unreadable
    /// entry counts.
    pub fn has_channel_dir(&self, channel: u64) -> bool {
        !not_found(&self.channel_dir(channel))
    }

    /// Any channel state outside a readable, standalone AGY spool holds pane initialization.
    pub(crate) fn has_pane_artifacts(&self, channel: u64) -> bool {
        self.has_channel_dir(channel) && !agy_spool::is_spool_only(&self.channel_dir(channel))
    }

    /// Channels whose directory holds an `init` entry, readable or not. Only canonical ids count,
    /// so `042` never stands for channel 42.
    pub fn channels_with_init(&self) -> io::Result<std::collections::BTreeSet<u64>> {
        let mut channels = std::collections::BTreeSet::new();
        for entry in std::fs::read_dir(&self.root)? {
            let name = entry?.file_name();
            let channel = name.to_str().and_then(|name| {
                let channel = name.parse::<u64>().ok()?;
                (channel != 0 && channel.to_string() == name).then_some(channel)
            });
            let Some(channel) = channel else { continue };
            let init = std::fs::symlink_metadata(self.channel_dir(channel).join(INIT_FILE));
            if !matches!(init, Err(error) if error.kind() == io::ErrorKind::NotFound) {
                channels.insert(channel);
            }
        }
        Ok(channels)
    }

    pub fn read_era(&self) -> Result<Option<OEra>, StoreError> {
        durable::read_json(&self.root.join(ERA_FILE))
    }

    pub(super) fn init_fingerprint(
        &self,
        channel: u64,
    ) -> Option<super::shadow::capture::Fingerprint> {
        if !cfg!(unix) {
            return None;
        }
        let meta = std::fs::metadata(self.channel_dir(channel).join(INIT_FILE)).ok()?;
        if !meta.is_file() {
            return None;
        }
        let fingerprint = super::shadow::capture::Fingerprint::of(&meta).ok()?;
        (fingerprint.ino != 0 && fingerprint.change != (0, 0)).then_some(fingerprint)
    }

    pub fn read_init(&self, channel: u64) -> Result<Option<Initialized>, StoreError> {
        let init: Option<Initialized> =
            durable::read_json(&self.channel_dir(channel).join(INIT_FILE))?;
        match init {
            Some(init) if init.channel != channel => Err(damage("init names another channel")),
            init => Ok(init),
        }
    }

    /// The origin `init` records; `Fresh` when it records none or there is no `init`.
    pub fn read_init_origin(&self, channel: u64) -> Result<InitOrigin, StoreError> {
        #[derive(Deserialize)]
        struct Recorded {
            #[serde(default)]
            origin: InitOrigin,
        }
        let init: Option<Recorded> =
            durable::read_json(&self.channel_dir(channel).join(INIT_FILE))?;
        Ok(init.map(|init| init.origin).unwrap_or_default())
    }

    /// Lays out the channel and an empty ledger, then publishes `init` exactly once.
    /// An era channel is never initialized again, even when its `init` is gone.
    pub(crate) fn init_channel(
        &self,
        init: &Initialized,
        scope: &InitScope,
    ) -> Result<(), StoreError> {
        self.init_channel_as(init, InitOrigin::Fresh, scope)
    }

    /// As `init_channel`, recording `origin`; a `Fresh` init keeps its old bytes.
    pub(crate) fn init_channel_as(
        &self,
        init: &Initialized,
        origin: InitOrigin,
        scope: &InitScope,
    ) -> Result<(), StoreError> {
        self.init_channel_checked(init, origin, scope, None, false)
    }

    fn publish_init(&self, init: &Initialized, origin: InitOrigin) -> Result<(), StoreError> {
        let sealed = self.read_era()?.map(|era| era.initial_channels);
        if sealed.is_some_and(|channels| channels.contains(&init.channel)) {
            return Err(damage("era channel cannot be initialized again"));
        }
        let dir = self.channel_dir(init.channel);
        durable::ensure_dir(&dir)?;
        durable::ensure_dir(&dir.join(SPOOL_DIR))?;
        durable::ensure_dir(&dir.join(CURSOR_DIR))?;
        ledger::create_empty(&dir.join(LEDGER_FILE))?;
        let bytes = match origin {
            InitOrigin::Fresh => serde_json::to_vec(init)?,
            origin => {
                let mut recorded = serde_json::to_value(init)?;
                recorded["origin"] = serde_json::to_value(origin)?;
                serde_json::to_vec(&recorded)?
            }
        };
        Ok(durable::create_once(&dir.join(INIT_FILE), &bytes)?)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn begin_era_as_for_test(
        &self,
        init: &Initialized,
        origin: InitOrigin,
        scope: &InitScope,
        child: Option<&crate::services::session_host::surface_policy::VerifiedSurface>,
    ) -> Result<(), StoreError> {
        self.begin_era_as(init, origin, scope, child)
    }

    /// A first activation's `init`: a later channel of a sealed era, or else the channel the era is
    /// sealed over. Opening the store finishes a takeover's seal a crash cut off after its `init`.
    /// A thread child's `init` also needs its verified relationship to its parent.
    pub(crate) fn begin_era_as(
        &self,
        init: &Initialized,
        origin: InitOrigin,
        scope: &InitScope,
        child: Option<&crate::services::session_host::surface_policy::VerifiedSurface>,
    ) -> Result<(), StoreError> {
        let _sealing = SEALING.lock().unwrap_or_else(PoisonError::into_inner);
        let sealed = self.read_era()?.is_some();
        // This build writes child stores; build-info reports the same switch to the deploy guard.
        self.init_channel_checked(init, origin, scope, child, true)?;
        if sealed {
            return Ok(());
        }
        #[cfg(any(test, feature = "test-support"))]
        durable::fault::strike(&self.root.join(ERA_FILE), durable::fault::Step::Write)?;
        self.seal(&OEra {
            switch_at: init.at,
            initial_channels: vec![init.channel],
        })
    }

    /// First writer start: initializes only channels still lacking `init`, then seals `o_era` once.
    /// A sealed era is returned unchanged; a damaged pre-era `init` stops the switch.
    pub(crate) fn begin_era(
        &self,
        channels: &[u64],
        switch_at: DateTime<Utc>,
        scope: &InitScope,
        mut init_for: impl FnMut(u64) -> Result<Initialized, StoreError>,
    ) -> Result<OEra, StoreError> {
        if let Some(era) = self.read_era()? {
            return Ok(era);
        }
        for &channel in channels {
            if self.read_init(channel)?.is_none() {
                let init = init_for(channel)?;
                if init.channel != channel {
                    return Err(StoreError::Rejected("init for another channel".into()));
                }
                self.init_channel(&init, scope)?;
            }
        }
        let initial_channels = channels.to_vec();
        let era = OEra {
            switch_at,
            initial_channels,
        };
        durable::create_once(&self.root.join(ERA_FILE), &serde_json::to_vec(&era)?)?;
        Ok(era)
    }

    /// Recovers one channel; `None` means it has no store and is not an era channel.
    pub fn open_channel(&self, era: &OEra, channel: u64) -> Result<Option<ChannelStore>, Halt> {
        self.open_channel_withdrawing(era, channel, None)
    }

    /// Recovers as `open_channel` does, first taking back `unsent` if it is the ledger's last line.
    pub fn open_channel_withdrawing(
        &self,
        era: &OEra,
        channel: u64,
        unsent: Option<&Unsent>,
    ) -> Result<Option<ChannelStore>, Halt> {
        #[cfg(any(test, feature = "test-support"))]
        durable::fault::note_open(&self.channel_dir(channel));
        let dir = self.channel_dir(channel);
        let _publication = source_refresh::recover(&dir)?;
        let init = match self.read_init(channel)? {
            Some(init) => init,
            None if era.initial_channels.contains(&channel) => {
                return Err(damage("era channel has no init").into());
            }
            None => return Ok(None),
        };
        for swept in [dir.clone(), dir.join(SPOOL_DIR), dir.join(CURSOR_DIR)] {
            durable::sweep_tmp(&swept).map_err(StoreError::from)?;
        }
        let started = std::time::Instant::now();
        let (ledger, withdrew) =
            ledger::recover_withdrawing(&dir.join(LEDGER_FILE), init.initial_anchor, unsent)?;
        let ledger_elapsed = started.elapsed();
        if withdrew {
            let serial = unsent.map(Unsent::serial);
            tracing::warn!(
                channel,
                serial,
                "[tui_o] withdrew a prepared entry whose append failed before its POST"
            );
        }
        #[cfg(any(test, feature = "test-support"))]
        durable::fault::strike(&dir, durable::fault::Step::SpoolRecovery)
            .map_err(StoreError::from)?;
        let started = std::time::Instant::now();
        let (sources, spool_records) = spool::recover_sources(&dir, &init, &ledger)?;
        let recovery = RecoveryCosts {
            ledger: ledger_elapsed,
            spool: started.elapsed(),
            spool_records,
        };
        let (segment_max, spool_cap) = (spool::SEGMENT_MAX_BYTES, spool::SPOOL_CAP_BYTES);
        Ok(Some(ChannelStore {
            dir,
            init,
            ledger,
            ledger_revision: 0,
            sources,
            spool_generation: 0,
            segment_max,
            spool_cap,
            failed: None,
            recovery,
        }))
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct RecoveryCosts {
    pub ledger: std::time::Duration,
    pub spool: std::time::Duration,
    pub spool_records: u64,
}

/// One recovered channel. After an I/O error it refuses writes until reopened through recovery.
pub struct ChannelStore {
    dir: PathBuf,
    init: Initialized,
    ledger: LedgerState,
    ledger_revision: u64,
    sources: BTreeMap<String, spool::SourceSpool>,
    spool_generation: u64,
    segment_max: u64,
    spool_cap: u64,
    /// The kind of the first I/O error, which leaves the store refusing writes.
    failed: Option<io::ErrorKind>,
    recovery: RecoveryCosts,
}

impl ChannelStore {
    pub(super) fn recovery_costs(&self) -> RecoveryCosts {
        self.recovery
    }

    pub fn init(&self) -> &Initialized {
        &self.init
    }

    pub fn ledger(&self) -> &LedgerState {
        &self.ledger
    }

    /// The in-memory ledger changes on append and source refresh.
    pub(super) fn ledger_revision(&self) -> u64 {
        self.ledger_revision
    }

    /// The runtime root of `<root>/o_store/<channel>`, beside which End records live.
    fn runtime_root(&self) -> Result<&Path, String> {
        (self.dir.parent())
            .filter(|parent| {
                parent
                    .file_name()
                    .is_some_and(|name| name == STORE_DIR_NAME)
            })
            .and_then(Path::parent)
            .ok_or_else(|| "the store has no runtime root".into())
    }

    #[cfg(not(unix))]
    pub(crate) fn codex_end_path(&self) -> Option<PathBuf> {
        None
    }

    /// The I/O error that made the store refuse writes, if any.
    pub fn io_failure(&self) -> Option<io::ErrorKind> {
        self.failed
    }

    /// Small segments let a test see GC keep or drop a source's older records.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_segment_max_for_tests(&mut self, max: u64) {
        self.segment_max = max;
    }

    /// Delivery entries only; GC uses its guarded writer and retained approvals are replayed.
    pub fn append_ledger(&mut self, entry: LedgerEntry) -> Result<(), StoreError> {
        if matches!(
            entry,
            LedgerEntry::SpoolGc { .. } | LedgerEntry::OperatorResume { .. }
        ) {
            return Err(StoreError::Rejected(
                "entry requires its dedicated writer".into(),
            ));
        }
        self.mutate(|store| store.write_ledger(entry))
    }

    fn write_ledger(&mut self, entry: LedgerEntry) -> Result<(), StoreError> {
        let at = Utc::now();
        let notice_format = matches!(&entry, LedgerEntry::InputNotice { .. })
            || matches!(&entry, LedgerEntry::Prepared { unit_key, notice_origin, .. }
                if unit_key.kind == super::shadow::UnitKind::InputNotice || notice_origin.is_some())
            || matches!(&entry, LedgerEntry::Excluded { unit_key, .. }
                if unit_key.kind == super::shadow::UnitKind::InputNotice);
        let store_root = self.dir.parent().expect("channel has store root");
        if notice_format {
            input_notice_floor::before_append(store_root, true)?;
        }
        if matches!(&entry, LedgerEntry::InputNotice { entry } if entry.records_scheduled_fire()) {
            input_notice_floor::before_scheduled_append(store_root)?;
        }
        ledger::append(&self.dir.join(LEDGER_FILE), at, &entry)?;
        self.ledger.apply(at, entry);
        self.ledger_revision = self.ledger_revision.wrapping_add(1);
        Ok(())
    }

    fn mutate<T>(
        &mut self,
        op: impl FnOnce(&mut Self) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        if self.failed.is_some() {
            return Err(StoreError::Rejected(
                "reopen the channel after an I/O error".into(),
            ));
        }
        let result = op(self);
        if let Err(StoreError::Io(error)) = &result {
            self.failed = Some(error.kind());
        }
        result
    }
}

#[cfg(test)]
#[cfg(windows)]
mod windows_tests {
    use super::*;

    #[test]
    fn enabling_the_store_is_refused_without_directory_fsync() {
        let runtime = tempfile::tempdir().unwrap();
        let config = StoreConfig { enabled: true };
        assert!(!PARENT_DIR_FSYNC_FLUSHES);
        assert_eq!(
            OStore::open_checked(&config, runtime.path(), PARENT_DIR_FSYNC_FLUSHES, |_| true)
                .err()
                .map(|error| error.kind()),
            Some(io::ErrorKind::Unsupported)
        );
        assert!(!runtime.path().join(STORE_DIR_NAME).exists());
        assert!(
            OStore::open_if_enabled(&StoreConfig { enabled: false }, runtime.path())
                .unwrap()
                .is_none()
        );
    }
}

#[cfg(any(test, feature = "test-support"))]
mod test_support;

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKind};

    pub(super) fn enabled(runtime: &Path) -> OStore {
        let config = StoreConfig { enabled: true };
        OStore::open_if_enabled(&config, runtime).unwrap().unwrap()
    }

    pub(super) fn initialized(channel: u64, sources: Vec<InitSource>) -> Initialized {
        let (initial_anchor, build_digest, at) = (100, "build-a".to_string(), Utc::now());
        Initialized {
            initial_binding_seq: None,
            policy_parent: None,
            channel,
            sources,
            initial_anchor,
            build_digest,
            at,
        }
    }

    pub(super) fn sealed(store: &OStore, channels: &[u64]) -> OEra {
        store
            .begin_fixture_era(channels, Utc::now(), |channel| {
                Ok(initialized(channel, Vec::new()))
            })
            .unwrap()
    }

    fn unit(native_key: &str) -> UnitKey {
        let (provider, kind) = (ShadowProvider::Claude, UnitKind::Body);
        UnitKey {
            channel_id: 7,
            provider,
            native_key: native_key.into(),
            kind,
        }
    }

    fn prepared(serial: u64, anchor_id: u64) -> LedgerEntry {
        let (unit_key, payload) = (unit(&format!("m{serial}")), format!("piece {serial}"));
        LedgerEntry::Prepared {
            tool_card_members: Vec::new(),
            reply_to: None,
            notice_origin: None,
            nonce: None,
            local_retry: None,
            serial,
            unit_key,
            piece_index: 0,
            payload,
            anchor_id,
            epoch: 3,
        }
    }

    fn halt_reason(result: Result<Option<ChannelStore>, Halt>) -> HaltReason {
        match result {
            Err(halt) => halt.reason,
            Ok(store) => panic!("expected a halt, opened: {}", store.is_some()),
        }
    }

    #[test]
    fn enabling_the_store_is_refused_where_directory_fsync_is_a_no_op() {
        let runtime = tempfile::tempdir().unwrap();
        let config = StoreConfig { enabled: true };
        let refused = OStore::open_checked(&config, runtime.path(), false, |_| true);
        assert_eq!(
            refused.err().map(|error| error.kind()),
            Some(io::ErrorKind::Unsupported)
        );
        assert!(!runtime.path().join(STORE_DIR_NAME).exists());
    }

    #[test]
    fn a_crash_before_the_era_initializes_only_channels_without_init() {
        let runtime = tempfile::tempdir().unwrap();
        let store = enabled(runtime.path());
        let survivor = initialized(1, Vec::new());
        store.init_fixture_channel(&survivor).unwrap();
        let mut asked = Vec::new();
        let era = store
            .begin_fixture_era(&[1, 2], Utc::now(), |channel| {
                asked.push(channel);
                Ok(initialized(channel, Vec::new()))
            })
            .unwrap();
        assert_eq!((asked, era.initial_channels.clone()), (vec![2], vec![1, 2]));
        assert_eq!(store.read_init(1).unwrap(), Some(survivor.clone()));
        assert!(
            store
                .init_fixture_channel(&initialized(1, Vec::new()))
                .is_err()
        );
        let again =
            store.begin_fixture_era(&[1, 2, 3], Utc::now(), |_| panic!("era already sealed"));
        assert_eq!(again.unwrap(), era);
        assert_eq!(store.read_init(1).unwrap(), Some(survivor));
    }

    #[test]
    fn missing_or_damaged_state_of_an_era_channel_halts_instead_of_reinitializing() {
        let runtime = tempfile::tempdir().unwrap();
        let store = enabled(runtime.path());
        let era = sealed(&store, &[1, 2, 3]);
        let dir = |channel: u64| {
            runtime
                .path()
                .join(STORE_DIR_NAME)
                .join(channel.to_string())
        };
        std::fs::remove_file(dir(1).join(INIT_FILE)).unwrap();
        std::fs::write(dir(2).join(INIT_FILE), b"{\"channel\":").unwrap();
        let mut third = store.open_channel(&era, 3).unwrap().unwrap();
        third.append_ledger(prepared(0, 100)).unwrap();
        third
            .append_ledger(LedgerEntry::NotFound { serial: 0 })
            .unwrap();
        let ledger = dir(3).join(LEDGER_FILE);
        let text = std::fs::read_to_string(&ledger)
            .unwrap()
            .replacen("\"at\"", "\"a!\"", 1);
        std::fs::write(&ledger, text).unwrap();
        for channel in [1, 2, 3] {
            assert_eq!(
                halt_reason(store.open_channel(&era, channel)),
                HaltReason::StoreDamage
            );
        }
        assert_eq!(
            store
                .begin_fixture_era(&[1, 2, 3], Utc::now(), |_| panic!("re-init"))
                .unwrap(),
            era
        );
        assert!(
            store
                .init_fixture_channel(&initialized(1, Vec::new()))
                .is_err()
        );
        assert!(!dir(1).join(INIT_FILE).exists());
        assert!(store.open_channel(&era, 9).unwrap().is_none());
    }

    #[test]
    fn opening_seals_the_era_only_over_a_sole_takeover_init_that_recovers() {
        let runtime = tempfile::tempdir().unwrap();
        let dir = |channel: u64| {
            runtime
                .path()
                .join(STORE_DIR_NAME)
                .join(channel.to_string())
        };
        let store = enabled(runtime.path());
        let takeover = InitOrigin::LateCodexTakeover;
        let init = initialized(1, Vec::new());
        store.init_fixture_channel_as(&init, takeover).unwrap();
        store
            .init_fixture_channel_as(&initialized(2, Vec::new()), takeover)
            .unwrap();
        assert_eq!(
            enabled(runtime.path()).read_era().unwrap(),
            None,
            "two inits"
        );
        std::fs::remove_dir_all(dir(2)).unwrap();
        std::fs::write(dir(1).join(LEDGER_FILE), b"damaged\n").unwrap();
        assert_eq!(enabled(runtime.path()).read_era().unwrap(), None, "damaged");
        std::fs::write(dir(1).join(LEDGER_FILE), b"").unwrap();
        let era = enabled(runtime.path()).read_era().unwrap().unwrap();
        assert_eq!((era.switch_at, era.initial_channels), (init.at, vec![1]));
        assert_eq!(store.read_init(1).unwrap(), Some(init));
    }

    /// A prelaunch init with no output a crash left without era is sealed on the next open and
    /// keeps its floor; a floorless or output-holding Fresh init stays unsealed.
    #[test]
    fn opening_seals_a_prelaunch_init_cut_off_before_its_era_but_not_a_floorless_or_sourced_one() {
        let floorless = initialized(1, Vec::new());
        assert!(
            !serde_json::to_string(&floorless)
                .unwrap()
                .contains("initial_binding_seq")
        );
        let runtime = tempfile::tempdir().unwrap();
        let store = enabled(runtime.path());
        store
            .init_fixture_channel_as(&floorless, InitOrigin::Fresh)
            .unwrap();
        assert_eq!(enabled(runtime.path()).read_era().unwrap(), None);

        let runtime = tempfile::tempdir().unwrap();
        let prelaunch = Initialized {
            initial_binding_seq: Some(4),
            ..initialized(1, Vec::new())
        };
        let store = enabled(runtime.path());
        store
            .init_fixture_channel_as(&prelaunch, InitOrigin::Fresh)
            .unwrap();
        let era = enabled(runtime.path()).read_era().unwrap().unwrap();
        assert_eq!(era.initial_channels, vec![1]);
        let opened = store.open_channel(&era, 1).unwrap().unwrap();
        assert_eq!(opened.init().binding_floor(None), Some(4));
        assert_eq!(opened.init().binding_floor(Some(6)), Some(6));

        // A Fresh init with a source and a floor is no prelaunch init: it stays unsealed.
        let runtime = tempfile::tempdir().unwrap();
        let (path, body) = (runtime.path().join("legacy.jsonl"), b"{}\n");
        std::fs::write(&path, body).unwrap();
        use sha2::Digest;
        let source = InitSource {
            source_id: crate::services::tui_o::shadow::binding_reader::source_id_for("s", &path)
                .unwrap(),
            delivery_start: body.len() as u64,
            prefix_hash: hex::encode(sha2::Sha256::digest(body)),
        };
        let sourced = Initialized {
            initial_binding_seq: Some(4),
            ..initialized(1, vec![source])
        };
        let store = enabled(runtime.path());
        store
            .init_fixture_channel_as(&sourced, InitOrigin::Fresh)
            .unwrap();
        assert_eq!(enabled(runtime.path()).read_era().unwrap(), None);

        // A bound transcript still empty holds no output: its prelaunch init seals at byte 0.
        let runtime = tempfile::tempdir().unwrap();
        let path = runtime.path().join("empty.jsonl");
        std::fs::write(&path, b"").unwrap();
        let source = InitSource {
            source_id: crate::services::tui_o::shadow::binding_reader::source_id_for("s", &path)
                .unwrap(),
            delivery_start: 0,
            prefix_hash: hex::encode(sha2::Sha256::digest(b"")),
        };
        let empty = Initialized {
            initial_binding_seq: Some(1),
            ..initialized(1, vec![source])
        };
        let store = enabled(runtime.path());
        store
            .init_fixture_channel_as(&empty, InitOrigin::Fresh)
            .unwrap();
        let era = enabled(runtime.path()).read_era().unwrap().unwrap();
        assert_eq!(era.initial_channels, vec![1]);
        assert!(store.open_channel(&era, 1).unwrap().is_some());
    }

    #[test]
    fn a_torn_ledger_append_is_cut_so_the_channel_reopens_and_keeps_appending() {
        let runtime = tempfile::tempdir().unwrap();
        let store = enabled(runtime.path());
        let era = sealed(&store, &[7]);
        let mut channel = store.open_channel(&era, 7).unwrap().unwrap();
        channel.append_ledger(prepared(0, 100)).unwrap();
        let path = runtime
            .path()
            .join(STORE_DIR_NAME)
            .join("7")
            .join(LEDGER_FILE);
        durable::append_synced(&path, br#"{"at":"2026-09-29T00:00:00Z","entry":{"ty"#).unwrap();
        let mut reopened = store.open_channel(&era, 7).unwrap().unwrap();
        assert_eq!(reopened.ledger(), channel.ledger());
        reopened
            .append_ledger(LedgerEntry::Posted {
                serial: 0,
                msg_id: 300,
                tool_card_members: Vec::new(),
                confirmation: None,
                settled_coord: None,
            })
            .unwrap();
        let last = store.open_channel(&era, 7).unwrap().unwrap();
        assert_eq!(
            (last.ledger().anchor(), last.ledger().unresolved()),
            (300, None)
        );
    }
}

#[cfg(any(test, feature = "test-support"))]
impl ChannelStore {
    /// Shrinks the segment and spool limits so a test can fill the spool.
    pub fn set_limits_for_test(&mut self, segment_max: u64, spool_cap: u64) {
        (self.segment_max, self.spool_cap) = (segment_max, spool_cap);
    }
}
