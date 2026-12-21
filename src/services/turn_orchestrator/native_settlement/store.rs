use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread::JoinHandle;

use serde::{Deserialize, Serialize};

use super::{
    AttemptId, AttemptPhase, Budget, ChannelSettlement, MigrationDrain, Refusal, SettlementEvent,
    SourceBinding, SourceId, SourceRoute, State,
};
#[cfg(unix)]
use super::{SourceGrant, SourceRelease, SourceSeal};
use crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot;
use crate::services::discord::runtime_store::AtomicWriteContext;
use crate::services::discord::runtime_store::durable_publish::{
    FlushStatus, critical_publish_status,
};

use super::{
    Attempt, ClearProgress, EffectDebt, InputRecord, NativeControls, RowKey, effects_and_delivery,
    state,
};

#[derive(Serialize, Deserialize)]
struct Format4 {
    revision: u64,
    #[serde(with = "pairs")]
    attempts: BTreeMap<AttemptId, Attempt>,
    inputs: BTreeMap<u64, InputRecord>,
    input_fence: u64,
    #[serde(with = "pairs")]
    rows: BTreeMap<RowKey, AttemptId>,
    floor: state::Floor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    migration_drain: Option<MigrationDrain>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty", with = "pairs")]
    effects: BTreeMap<AttemptId, EffectDebt>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    deliveries: BTreeMap<u64, effects_and_delivery::PendingDelivery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    clear: Option<ClearProgress>,
    #[serde(default, skip_serializing_if = "NativeControls::is_empty")]
    controls: NativeControls,
}

impl Format4 {
    fn restore(self) -> Result<State, StoreError> {
        let mut state = State {
            revision: self.revision,
            attempts: self.attempts,
            inputs: self.inputs,
            input_fence: self.input_fence,
            rows: self.rows,
            floor: self.floor,
            migration_drain: self.migration_drain,
            deliveries: self.deliveries,
            clear: self.clear,
            controls: self.controls,
        };
        for (id, debt) in self.effects {
            state
                .attempts
                .get_mut(&id)
                .ok_or_else(|| StoreError::Corrupt("orphan native effect".into()))?
                .phase
                .set_effect(debt)
                .map_err(|_| StoreError::Corrupt("native effect outcome mismatch".into()))?;
        }
        Ok(state)
    }
}

impl Serialize for State {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("revision", &self.revision)?;
        map.serialize_entry("attempts", &self.attempts.iter().collect::<Vec<_>>())?;
        map.serialize_entry("inputs", &self.inputs)?;
        map.serialize_entry("input_fence", &self.input_fence)?;
        map.serialize_entry("rows", &self.rows.iter().collect::<Vec<_>>())?;
        map.serialize_entry("floor", &self.floor)?;
        if let Some(drain) = &self.migration_drain {
            map.serialize_entry("migration_drain", drain)?;
        }
        let effects = self.effects().collect::<Vec<_>>();
        if !effects.is_empty() {
            map.serialize_entry("effects", &effects)?;
        }
        if !self.deliveries.is_empty() {
            map.serialize_entry("deliveries", &self.deliveries)?;
        }
        if let Some(clear) = &self.clear {
            map.serialize_entry("clear", clear)?;
        }
        if !self.controls.is_empty() {
            map.serialize_entry("controls", &self.controls)?;
        }
        map.end()
    }
}

#[cfg(test)]
impl<'de> Deserialize<'de> for State {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Format4::deserialize(deserializer)?
            .restore()
            .map_err(|e| serde::de::Error::custom(format!("{e:?}")))
    }
}

const FORMAT: u32 = 4;

static OPEN: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);

#[derive(Debug, PartialEq, Eq)]
pub enum StoreError {
    InvalidNamespace,
    Reservation(String),
    BeforeEffect(crate::services::turn_orchestrator::queued_head::v2::BeforeEffect),
    ForeignRoot,
    PredecessorLive,
    Unreadable(String),
    Corrupt(String),
    Refused(Refusal),
    PublishFailed(String),
    Unconfirmed(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootStamp {
    pub(super) namespace: String,
    pub(super) channel: u64,
    pub(super) epoch: u64,
    pub(super) revision: u64,
    pub(super) digest: String,
}

impl BootStamp {
    fn accepts(&self, epoch: u64, revision: u64, digest: &str) -> bool {
        epoch >= self.epoch
            && revision >= self.revision
            && (revision > self.revision || digest == self.digest)
    }
}

#[derive(Serialize, Deserialize)]
struct Envelope<S> {
    format: u32,
    namespace: String,
    channel: u64,
    epoch: u64,
    digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lineage: Option<uuid::Uuid>,
    state: S,
}

pub(super) struct Slot(PathBuf);

impl Drop for Slot {
    fn drop(&mut self) {
        OPEN.lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&self.0);
    }
}

struct Worker {
    thread: JoinHandle<Result<FlushStatus, String>>,
    done: tokio::sync::oneshot::Receiver<()>,
}

pub struct ChannelStore {
    _root: OwnedRuntimeRoot,
    runtime: PathBuf,
    pub(super) namespace: String,
    settlement: ChannelSettlement,
    flight: Option<(u64, usize, Worker)>,
    size: usize,
    lineage: Option<uuid::Uuid>,
    slot: Arc<Slot>,
}

impl ChannelStore {
    pub fn open(
        root: &OwnedRuntimeRoot,
        runtime_root: &Path,
        namespace: &str,
        channel: u64,
        budget: Budget,
    ) -> Result<Self, StoreError> {
        Self::open_inner(root, runtime_root, namespace, channel, budget, None)
            .map(|(store, _)| store)
    }

    #[cfg(unix)]
    pub(super) fn open_activated(
        root: &OwnedRuntimeRoot,
        runtime_root: &Path,
        namespace: &str,
        channel: u64,
        lineage: uuid::Uuid,
        previous: Option<&BootStamp>,
    ) -> Result<(Self, String), StoreError> {
        Self::open_inner(
            root,
            runtime_root,
            namespace,
            channel,
            Budget::default(),
            Some((lineage, previous)),
        )
    }

    fn open_inner(
        root: &OwnedRuntimeRoot,
        runtime_root: &Path,
        namespace: &str,
        channel: u64,
        budget: Budget,
        activation: Option<(uuid::Uuid, Option<&BootStamp>)>,
    ) -> Result<(Self, String), StoreError> {
        let (runtime, slot) = reserve_slot(root, runtime_root, namespace, channel)?;
        let current = load_existing(&slot.0, namespace, channel)?;
        let lineage = activation.map(|(lineage, _)| lineage);
        let foreign = match (&current, activation) {
            (Some((envelope, _)), Some((lineage, Some(previous)))) => {
                envelope.lineage != Some(lineage)
                    || !previous.accepts(envelope.epoch, envelope.state.revision, &envelope.digest)
            }
            (Some((envelope, _)), Some((lineage, None))) => {
                envelope.lineage != Some(lineage) || envelope.state.revision != 0
            }
            (None, Some((_, Some(_)))) => true,
            (Some((envelope, _)), None) => envelope.lineage.is_some(),
            (None, _) => false,
        };
        if foreign {
            return Err(StoreError::Corrupt("native boot lineage mismatch".into()));
        }
        if let (Some((envelope, size)), Some(_)) = (&current, activation) {
            envelope
                .state
                .validate_boot(namespace, channel, envelope.epoch, *size)?;
        }
        let mut settlement = load(current.map(|(envelope, _)| envelope), channel, budget)?;
        let compact_passive = activation.is_some_and(|(_, previous)| previous.is_some())
            && settlement.committed.migration_drain.is_none();
        let mut bytes = opening_snapshot(namespace, lineage, &mut settlement)?;
        let mut revision = None;
        if compact_passive
            && settlement
                .committed
                .migration_drain
                .as_ref()
                .is_some_and(|drain| {
                    drain.normalized_bytes <= budget.candidate_bytes as u64
                        && budget.admits(&settlement.committed)
                })
            && let Some(next) = settlement
                .apply(settlement.epoch(), SettlementEvent::CompactDrain)
                .map_err(StoreError::Refused)?
        {
            bytes = candidate(namespace, &mut settlement, bytes.len(), lineage)?;
            revision = Some(next);
        }
        let state = settlement.pending.as_ref().unwrap_or(&settlement.committed);
        let digest = scoped_digest(state, lineage).map_err(StoreError::Corrupt)?;
        confirmed(write(&runtime, &slot.0, &bytes))?;
        if let Some(revision) = revision
            && !settlement.commit_ack(revision)
        {
            return Err(StoreError::Unconfirmed(
                "native open compaction was not promoted".into(),
            ));
        }
        Ok((
            Self {
                _root: root.clone(),
                runtime,
                namespace: namespace.into(),
                settlement,
                flight: None,
                size: bytes.len(),
                lineage,
                slot,
            },
            digest,
        ))
    }

    pub fn effect_io<R: Send + 'static>(
        &self,
        work: impl FnOnce() -> R + Send + 'static,
    ) -> tokio::task::JoinHandle<R> {
        let held = (self._root.clone(), Arc::clone(&self.slot));
        tokio::task::spawn_blocking(move || {
            let _held = held;
            work()
        })
    }

    pub fn runtime_base(&self) -> &Path {
        &self.runtime
    }

    pub fn is_activated(&self) -> bool {
        self.lineage.is_some()
    }

    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    pub fn settlement(&self) -> &ChannelSettlement {
        &self.settlement
    }

    pub fn apply(&mut self, epoch: u64, event: SettlementEvent) -> Result<Option<u64>, StoreError> {
        let Some(revision) = (self.settlement)
            .apply(epoch, event)
            .map_err(StoreError::Refused)?
        else {
            return Ok(None);
        };
        let encoded = candidate(
            &self.namespace,
            &mut self.settlement,
            self.size,
            self.lineage,
        );
        let (root, path) = (self.runtime.clone(), self.slot.0.clone());
        let refused = match encoded {
            Ok(bytes) => {
                let len = bytes.len();
                match publish(root, path, bytes) {
                    Ok(worker) => {
                        self.flight = Some((revision, len, worker));
                        return Ok(Some(revision));
                    }
                    Err(error) => StoreError::PublishFailed(error),
                }
            }
            Err(error) => error,
        };
        self.settlement.commit_failed(revision);
        Err(refused)
    }

    pub(super) async fn commit_new(
        &mut self,
        epoch: u64,
        event: SettlementEvent,
    ) -> Result<(), StoreError> {
        self.commit_event_at(epoch, event)
            .await?
            .ok_or(StoreError::Refused(Refusal::AttemptExists))?;
        Ok(())
    }

    pub(super) async fn commit_event(
        &mut self,
        event: SettlementEvent,
    ) -> Result<Option<u64>, StoreError> {
        self.commit_event_at(self.settlement.epoch(), event).await
    }

    async fn commit_event_at(
        &mut self,
        epoch: u64,
        event: SettlementEvent,
    ) -> Result<Option<u64>, StoreError> {
        if self.settlement.pending.is_some() {
            self.resume_publication().await?;
        }
        let Some(revision) = self.apply(epoch, event)? else {
            return Ok(None);
        };
        if self.resume_publication().await? != Some(revision)
            || self.settlement.revision() != revision
            || self.settlement.epoch() != epoch
        {
            return Err(StoreError::Unconfirmed(
                "stale commit acknowledgement".into(),
            ));
        }
        Ok(Some(revision))
    }

    pub async fn resume_publication(&mut self) -> Result<Option<u64>, StoreError> {
        #[cfg(unix)]
        if self.flight.is_none()
            && let Some(next) = self.settlement.pending.as_ref()
        {
            let revision = next.revision;
            let bytes = encode(
                &self.namespace,
                self.settlement.channel(),
                self.settlement.epoch(),
                self.lineage,
                next,
            )
            .map_err(StoreError::Unconfirmed)?;
            let len = bytes.len();
            let (root, path) = (self.runtime.clone(), self.slot.0.clone());
            self.effect_io(move || {
                let verify = || match read_owned(&path)? {
                    Some(visible) if visible == bytes => Ok(()),
                    _ => Err(StoreError::Unconfirmed(
                        "visible native snapshot differs from the pending commit".into(),
                    )),
                };
                verify()?;
                confirm_legacy_file(&root, &path)?;
                verify()
            })
            .await
            .map_err(|error| StoreError::Unconfirmed(error.to_string()))??;
            if !self.settlement.commit_ack(revision) {
                return Err(StoreError::Unconfirmed(
                    "native readback acknowledgement changed".into(),
                ));
            }
            self.size = len;
            return Ok(Some(revision));
        }
        if let Some((_, _, worker)) = &mut self.flight {
            let _ = (&mut worker.done).await;
        }
        self.wait_commit()
    }

    pub fn wait_commit(&mut self) -> Result<Option<u64>, StoreError> {
        let Some((revision, len, worker)) = self.flight.take() else {
            return Ok(None);
        };
        let Ok(written) = worker.thread.join() else {
            return Err(StoreError::Unconfirmed("store worker panicked".into()));
        };
        match confirmed(written) {
            Ok(()) if self.settlement.commit_ack(revision) => {
                self.size = len;
                Ok(Some(revision))
            }
            Ok(()) => Err(StoreError::Unconfirmed(
                "store acknowledgement was not promoted".into(),
            )),
            Err(error) => {
                if matches!(error, StoreError::PublishFailed(_)) {
                    self.settlement.commit_failed(revision);
                }
                Err(error)
            }
        }
    }
}

impl Drop for ChannelStore {
    fn drop(&mut self) {
        if let Some((_, _, worker)) = self.flight.take() {
            let _ = worker.thread.join();
        }
    }
}

fn reserve_slot(
    root: &OwnedRuntimeRoot,
    runtime_root: &Path,
    namespace: &str,
    channel: u64,
) -> Result<(PathBuf, Arc<Slot>), StoreError> {
    let (runtime, dir) = namespace_dir(root, runtime_root, namespace)?;
    Ok((runtime, reserve_path(dir.join(format!("{channel}.json")))?))
}

pub(super) fn reserve_path(path: PathBuf) -> Result<Arc<Slot>, StoreError> {
    let mut open = OPEN.lock().unwrap_or_else(|error| error.into_inner());
    if !open.insert(path.clone()) {
        return Err(StoreError::PredecessorLive);
    }
    Ok(Arc::new(Slot(path)))
}

pub(super) fn namespace_dir(
    root: &OwnedRuntimeRoot,
    runtime_root: &Path,
    namespace: &str,
) -> Result<(PathBuf, PathBuf), StoreError> {
    let named = namespace.split('/').all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    });
    if !named || namespace.matches('/').count() > 1 {
        return Err(StoreError::InvalidNamespace);
    }
    let runtime = runtime_root
        .canonicalize()
        .map_err(|error| StoreError::Unreadable(error.to_string()))?;
    if !root.covers(&runtime) {
        return Err(StoreError::ForeignRoot);
    }
    let dir = runtime
        .join("runtime/native-settlement")
        .join(namespace.replace('/', "~"));
    check_directory(&runtime, &dir)?;
    Ok((runtime, dir))
}

pub(super) fn check_directory(runtime: &Path, dir: &Path) -> Result<(), StoreError> {
    for parent in dir.ancestors().take_while(|path| *path != runtime) {
        match std::fs::symlink_metadata(parent) {
            Ok(metadata) if !metadata.is_dir() => return Err(StoreError::ForeignRoot),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(StoreError::Unreadable(error.to_string())),
        }
    }
    Ok(())
}

pub(super) fn read_owned(path: &Path) -> Result<Option<String>, StoreError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() => return Err(StoreError::ForeignRoot),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(StoreError::Unreadable(error.to_string())),
    }
    match path.canonicalize() {
        Ok(actual) if actual == path => {}
        Ok(_) => return Err(StoreError::ForeignRoot),
        Err(error) => return Err(StoreError::Unreadable(error.to_string())),
    }
    std::fs::read_to_string(path)
        .map(Some)
        .map_err(|error| StoreError::Unreadable(error.to_string()))
}

#[cfg(unix)]
pub(super) fn source_route(
    path: &Path,
    namespace: &str,
    channel: u64,
    lineage: uuid::Uuid,
    stamp: Option<&BootStamp>,
    source: &super::SourceId,
    (device, session): (u64, &str),
) -> Result<Option<(super::SourceId, super::SourceRoute)>, StoreError> {
    let Some((envelope, _)) = load_existing(path, namespace, channel)? else {
        return if stamp.is_none() {
            Ok(None)
        } else {
            Err(StoreError::Corrupt(
                "native source owner snapshot missing".into(),
            ))
        };
    };
    if envelope.lineage != Some(lineage)
        || !stamp.map_or(envelope.state.revision == 0, |stamp| {
            stamp.accepts(envelope.epoch, envelope.state.revision, &envelope.digest)
        })
    {
        return Err(StoreError::Corrupt(
            "native source owner lineage mismatch".into(),
        ));
    }
    let mut routes = envelope
        .state
        .floor
        .routes
        .into_iter()
        .filter(|(key, route)| {
            key.ino == source.ino
                && route.binding.session == session
                && route.binding.file == [device, source.ino]
        });
    let found = routes.next();
    if routes.next().is_some() {
        return Err(StoreError::Corrupt(
            "native source alias is ambiguous".into(),
        ));
    }
    Ok(found)
}

#[cfg(unix)]
pub(super) fn claims_projection(
    path: &Path,
    namespace: &str,
    channel: u64,
    lineage: uuid::Uuid,
    stamp: Option<&BootStamp>,
    matches: impl Fn(&super::Attribution) -> bool,
) -> Result<bool, StoreError> {
    let _unopened = if stamp.is_none() {
        Some(reserve_path(path.to_path_buf())?)
    } else {
        None
    };
    let (envelope, _) = load_existing(path, namespace, channel)?
        .ok_or_else(|| StoreError::Corrupt("active native projection snapshot missing".into()))?;
    if envelope.lineage != Some(lineage)
        || envelope.epoch == 0
        || !stamp.map_or_else(
            || envelope.state.revision == 0 && envelope.state.attempts.is_empty(),
            |stamp| stamp.accepts(envelope.epoch, envelope.state.revision, &envelope.digest),
        )
    {
        return Err(StoreError::Corrupt(
            "native projection owner lineage mismatch".into(),
        ));
    }
    Ok(envelope.state.attempts.values().any(|attempt| {
        !matches!(
            attempt.phase,
            super::AttemptPhase::Retired { .. }
                | super::AttemptPhase::NotSent { .. }
                | super::AttemptPhase::Abandoned { .. }
        ) && attempt.attribution.as_deref().is_some_and(&matches)
    }))
}

#[cfg(unix)]
pub(super) fn protected_projection(
    root: &OwnedRuntimeRoot,
    runtime_root: &Path,
    namespace: &str,
    channel: u64,
    lineage: uuid::Uuid,
    stamp: &BootStamp,
) -> Result<bool, StoreError> {
    let (_runtime, slot) = reserve_slot(root, runtime_root, namespace, channel)?;
    let (envelope, size) = load_existing(&slot.0, namespace, channel)?
        .ok_or_else(|| StoreError::Corrupt("active native channel snapshot missing".into()))?;
    if envelope.lineage != Some(lineage)
        || !stamp.accepts(envelope.epoch, envelope.state.revision, &envelope.digest)
    {
        return Err(StoreError::Corrupt("native boot lineage mismatch".into()));
    }
    envelope
        .state
        .validate_boot(namespace, channel, envelope.epoch, size)?;
    let state = envelope.state;
    Ok(state.clear.as_ref().is_some_and(|clear| !clear.confirmed())
        || state.attempts.values().any(|attempt| {
            attempt.attribution.is_some()
                && !matches!(
                    attempt.phase,
                    super::AttemptPhase::NotSent { .. }
                        | super::AttemptPhase::Abandoned { .. }
                        | super::AttemptPhase::Retired { .. }
                )
        })
        || state.effects().any(|(_, debt)| debt.next().is_some()))
}

fn publish(root: PathBuf, path: PathBuf, bytes: String) -> Result<Worker, String> {
    let (ready, done) = tokio::sync::oneshot::channel();
    let thread = std::thread::Builder::new()
        .name("native-settlement-io".into())
        .spawn(move || {
            let result = write(&root, &path, &bytes);
            let _ = ready.send(());
            result
        })
        .map_err(|error| error.to_string())?;
    Ok(Worker { thread, done })
}

pub(super) fn write(root: &Path, path: &Path, bytes: &str) -> Result<FlushStatus, String> {
    let context = AtomicWriteContext::new("native-settlement").durable_root(root);
    critical_publish_status(path, bytes, context)
}

pub(super) fn confirmed(written: Result<FlushStatus, String>) -> Result<(), StoreError> {
    match written {
        Ok(FlushStatus::SyncFailed { error, .. }) => Err(StoreError::Unconfirmed(error)),
        Ok(FlushStatus::UnflushedPlatform) => {
            Err(StoreError::Unconfirmed("directory sync unsupported".into()))
        }
        Ok(FlushStatus::Flushed) => Ok(()),
        Err(error) => Err(StoreError::PublishFailed(error)),
    }
}

pub(super) fn scoped_digest(
    state: &impl Serialize,
    lineage: Option<uuid::Uuid>,
) -> Result<String, String> {
    let mut hash = blake3::Hasher::new();
    match lineage {
        Some(lineage) => serde_json::to_writer(&mut hash, &(lineage, state)),
        None => serde_json::to_writer(&mut hash, state),
    }
    .map_err(|error| error.to_string())?;
    Ok(hash.finalize().to_hex().to_string())
}

fn encode(
    namespace: &str,
    channel: u64,
    epoch: u64,
    lineage: Option<uuid::Uuid>,
    state: &State,
) -> Result<String, String> {
    let envelope = Envelope {
        format: FORMAT,
        namespace: namespace.into(),
        channel,
        epoch,
        digest: scoped_digest(state, lineage)?,
        lineage,
        state,
    };
    serde_json::to_string(&envelope).map_err(|error| error.to_string())
}

pub(super) fn opening_snapshot(
    namespace: &str,
    lineage: Option<uuid::Uuid>,
    settlement: &mut ChannelSettlement,
) -> Result<String, StoreError> {
    let (channel, epoch) = (settlement.channel, settlement.epoch);
    let state = &mut settlement.committed;
    let snapshot = |state: &State| {
        encode(namespace, channel, epoch, lineage, state).map_err(StoreError::PublishFailed)
    };
    let bytes = snapshot(state)?;
    if let Some(drain) = &state.migration_drain {
        if bytes.len() as u64 > drain.quota {
            return Err(StoreError::Corrupt("migration quota exceeded".into()));
        }
        return Ok(bytes);
    }
    if settlement.budget.normal(state, bytes.len() as u128) {
        return Ok(bytes);
    }
    state.migration_drain =
        Some(MigrationDrain::freeze(state, bytes.len()).map_err(StoreError::PublishFailed)?);
    snapshot(state)
}

fn candidate(
    namespace: &str,
    settlement: &mut ChannelSettlement,
    size: usize,
    lineage: Option<uuid::Uuid>,
) -> Result<String, StoreError> {
    let (channel, epoch, budget) = (settlement.channel, settlement.epoch, settlement.budget);
    let state = settlement
        .pending
        .as_mut()
        .ok_or_else(|| StoreError::PublishFailed("candidate missing".into()))?;
    let snapshot = |state: &State| {
        encode(namespace, channel, epoch, lineage, state).map_err(StoreError::PublishFailed)
    };
    let limit = if let Some(drain) = state.migration_drain.take() {
        let mut bytes = snapshot(state)?;
        let epoch_room = (u64::MAX.ilog10() - epoch.ilog10()) as usize;
        let excess = (bytes.len() + epoch_room).saturating_sub(budget.candidate_bytes);
        if excess > 0 && budget.admits(state) {
            let before = state.attempts.len();
            budget.prune(state, excess);
            if state.attempts.len() != before {
                bytes = snapshot(state)?;
            }
        }
        let reserve = drain
            .completion_reserve(state)
            .map_err(StoreError::PublishFailed)?;
        if bytes.len() as u64 <= drain.quota
            && budget.normal(state, (bytes.len() + epoch_room) as u128 + reserve)
        {
            return Ok(bytes);
        }
        let quota = drain.quota;
        state.migration_drain = Some(drain);
        quota
    } else {
        size.max(budget.candidate_bytes) as u64
    };
    let bytes = snapshot(state)?;
    if bytes.len() as u64 > limit {
        return Err(StoreError::Refused(Refusal::OverBudget));
    }
    Ok(bytes)
}

fn load(
    envelope: Option<Envelope<State>>,
    channel: u64,
    budget: Budget,
) -> Result<ChannelSettlement, StoreError> {
    let Some(envelope) = envelope else {
        return Ok(ChannelSettlement::new(channel, 1, budget));
    };
    Ok(ChannelSettlement {
        channel,
        epoch: envelope
            .epoch
            .checked_add(1)
            .ok_or_else(|| StoreError::Corrupt("native owner epoch exhausted".into()))?,
        budget,
        issued: envelope.state.revision,
        committed: envelope.state,
        pending: None,
    })
}

fn load_existing(
    path: &Path,
    namespace: &str,
    channel: u64,
) -> Result<Option<(Envelope<State>, usize)>, StoreError> {
    let Some(raw) = read_owned(path)? else {
        return Ok(None);
    };
    let envelope: Envelope<Format4> =
        serde_json::from_str(&raw).map_err(|error| StoreError::Corrupt(error.to_string()))?;
    if envelope.format != FORMAT
        || envelope.namespace != namespace
        || envelope.channel != channel
        || envelope.digest
            != scoped_digest(&envelope.state, envelope.lineage).map_err(StoreError::Corrupt)?
    {
        return Err(StoreError::Corrupt(
            "native settlement envelope mismatch".into(),
        ));
    }
    let Envelope {
        format,
        namespace,
        channel,
        epoch,
        digest,
        lineage,
        state,
    } = envelope;
    Ok(Some((
        Envelope {
            format,
            namespace,
            channel,
            epoch,
            digest,
            lineage,
            state: state.restore()?,
        },
        raw.len(),
    )))
}

pub(super) mod pairs {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(crate) fn serialize<K: Serialize, V: Serialize, S: Serializer>(
        map: &BTreeMap<K, V>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(map)
    }

    pub(crate) fn deserialize<'de, K, V, D>(deserializer: D) -> Result<BTreeMap<K, V>, D::Error>
    where
        K: Deserialize<'de> + Ord,
        V: Deserialize<'de>,
        D: Deserializer<'de>,
    {
        Vec::<(K, V)>::deserialize(deserializer).map(|pairs| pairs.into_iter().collect())
    }
}

#[cfg(unix)]
pub fn confirm_legacy_file(runtime: &Path, path: &Path) -> Result<(), StoreError> {
    use crate::services::discord::runtime_store::durable_publish::{
        FlushStatus, flush_chain_before_publish,
    };
    if !path.starts_with(runtime)
        || path
            .canonicalize()
            .map_err(|error| StoreError::Unconfirmed(error.to_string()))?
            != path
    {
        return Err(StoreError::Corrupt(
            "legacy native authority escaped its root".into(),
        ));
    }
    let held = same_file::Handle::from_path(path)
        .map_err(|error| StoreError::Unconfirmed(error.to_string()))?;
    let file = held.as_file();
    if !file
        .metadata()
        .map_err(|error| StoreError::Unconfirmed(error.to_string()))?
        .is_file()
    {
        return Err(StoreError::Corrupt(
            "legacy native authority is not a regular file".into(),
        ));
    }
    file.sync_all()
        .map_err(|error| StoreError::Unconfirmed(error.to_string()))?;
    if same_file::Handle::from_path(path)
        .map_err(|error| StoreError::Unconfirmed(error.to_string()))?
        != held
    {
        return Err(StoreError::Unconfirmed(
            "legacy native authority changed during confirmation".into(),
        ));
    }
    match flush_chain_before_publish(runtime, path) {
        FlushStatus::Flushed => Ok(()),
        failure => Err(StoreError::Unconfirmed(format!(
            "legacy native authority not durable: {failure:?}"
        ))),
    }
}

impl ChannelStore {
    pub fn source_route(&self, source: &SourceId) -> Option<&SourceRoute> {
        self.settlement().committed.floor.routes.get(source)
    }

    pub fn source_bindings(&self, logical: &str, nonce: &str) -> Vec<(SourceId, SourceBinding)> {
        self.settlement()
            .committed
            .floor
            .routes
            .iter()
            .filter(|(_, route)| {
                route.release.is_none()
                    && route.seal.is_none()
                    && route.binding.nonce == nonce
                    && route.binding.logical == logical
            })
            .map(|(source, route)| (source.clone(), route.binding.clone()))
            .collect()
    }

    #[cfg(unix)]
    pub async fn stage_source_grant(
        &mut self,
        attempt: &AttemptId,
        grant: SourceGrant,
    ) -> Result<(), StoreError> {
        self.commit_event(super::SettlementEvent::StageSourceGrant {
            attempt: attempt.clone(),
            grant,
        })
        .await
        .map(|_| ())
    }

    #[cfg(unix)]
    pub fn staged_source_grants(&self) -> Vec<(AttemptId, SourceGrant)> {
        self.settlement()
            .attempts()
            .filter_map(|(id, attempt)| {
                let grant = attempt.attribution.as_ref()?.source_grant.as_ref()?;
                Some((id.clone(), grant.clone()))
            })
            .collect()
    }

    #[cfg(unix)]
    pub async fn seal_source(
        &mut self,
        source: SourceId,
        seal: SourceSeal,
    ) -> Result<(), StoreError> {
        self.commit_event(super::SettlementEvent::SealSource { source, seal })
            .await
            .map(|_| ())
    }

    #[cfg(unix)]
    pub fn check_source_release(
        &self,
        source: &SourceId,
        release: &SourceRelease,
    ) -> Result<(), StoreError> {
        super::state::closing_ordinals(&self.settlement().committed, source, release)
            .map(drop)
            .map_err(StoreError::Refused)
    }

    #[cfg(unix)]
    pub async fn release_source(
        &mut self,
        source: SourceId,
        release: SourceRelease,
    ) -> Result<(), StoreError> {
        self.commit_event(super::SettlementEvent::ReleaseSource { source, release })
            .await
            .map(|_| ())
    }

    pub(super) fn check_source_owner(
        &self,
        attempt: &AttemptId,
        range: Option<(u64, u64)>,
    ) -> Result<(), StoreError> {
        if !self.is_activated() {
            return Ok(());
        }
        let source = self
            .settlement()
            .attempt(attempt)
            .and_then(|attempt| attempt.phase.source())
            .ok_or(StoreError::Refused(Refusal::Unbound))?;
        if !self.source_route(&source.source).is_some_and(|route| {
            route.allows(source)
                && range.is_none_or(|(start, end)| {
                    route.floor <= start
                        && route.seal.as_ref().is_none_or(|seal| end <= seal.through)
                })
        }) {
            return Err(StoreError::Refused(Refusal::ForeignSource));
        }
        Ok(())
    }
}

impl State {
    pub(super) fn validate_boot(
        &self,
        namespace: &str,
        channel: u64,
        epoch: u64,
        size: usize,
    ) -> Result<(), StoreError> {
        if epoch == 0
            || self
                .migration_drain
                .as_ref()
                .is_some_and(|frozen| size as u64 > frozen.quota)
            || self.attempts.values().any(|input| {
                matches!(input.phase, AttemptPhase::OutcomeCommitted { .. })
                    && input.phase.effect().is_none()
            })
        {
            return Err(StoreError::Corrupt(
                "native boot obligations invalid".into(),
            ));
        }
        #[cfg(unix)]
        if let Some(clear) = &self.clear {
            clear
                .validate_selector_scope(namespace, channel)
                .map_err(|reason| StoreError::Corrupt(reason.into()))?;
        }
        let _ = (namespace, channel);
        Ok(())
    }
}
