use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread::JoinHandle;

use serde::{Deserialize, Serialize};

use super::{Budget, ChannelSettlement, MigrationDrain, Refusal, SettlementEvent, State};
use crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot;
use crate::services::discord::runtime_store::AtomicWriteContext;
use crate::services::discord::runtime_store::durable_publish::{
    FlushStatus, critical_publish_status,
};

const FORMAT: u32 = 4;

static OPEN: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);

#[derive(Debug, PartialEq, Eq)]
pub enum StoreError {
    InvalidNamespace,
    Reservation(String),
    ForeignRoot,
    PredecessorLive,
    Unreadable(String),
    Corrupt(String),
    Refused(Refusal),
    PublishFailed(String),
    Unconfirmed(String),
}

#[derive(Serialize, Deserialize)]
struct Envelope<S> {
    format: u32,
    namespace: String,
    channel: u64,
    epoch: u64,
    digest: String,
    state: S,
}

struct Slot(PathBuf);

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
        let (runtime, slot) = reserve_slot(root, runtime_root, namespace, channel)?;
        let mut settlement = load(&slot.0, namespace, channel, budget)?;
        let bytes = opening_snapshot(namespace, &mut settlement)?;
        confirmed(write(&runtime, &slot.0, &bytes))?;
        Ok(Self {
            _root: root.clone(),
            runtime,
            namespace: namespace.into(),
            settlement,
            flight: None,
            size: bytes.len(),
            slot,
        })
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

    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    pub fn settlement(&self) -> &ChannelSettlement {
        &self.settlement
    }

    pub fn apply(&mut self, epoch: u64, event: SettlementEvent) -> Result<Option<u64>, StoreError> {
        #[cfg(unix)]
        let initial_import =
            self.settlement.revision() == 0 && matches!(event, SettlementEvent::Restore(_));
        #[cfg(not(unix))]
        let initial_import = false;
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
            initial_import,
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
        let Some(revision) = self.apply(epoch, event)? else {
            return Ok(None);
        };
        if let Some((_, _, worker)) = &mut self.flight {
            let _ = (&mut worker.done).await;
        }
        if self.wait_commit()? != Some(revision)
            || self.settlement.revision() != revision
            || self.settlement.epoch() != epoch
        {
            return Err(StoreError::Unconfirmed(
                "stale commit acknowledgement".into(),
            ));
        }
        Ok(Some(revision))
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
    let dir = runtime.join("runtime/native-settlement");
    let path = dir
        .join(namespace.replace('/', "~"))
        .join(format!("{channel}.json"));
    let mut open = OPEN.lock().unwrap_or_else(|error| error.into_inner());
    if !open.insert(path.clone()) {
        return Err(StoreError::PredecessorLive);
    }
    drop(open);
    Ok((runtime, Arc::new(Slot(path))))
}

#[cfg(unix)]
pub(super) fn inspect_boot(
    root: &OwnedRuntimeRoot,
    runtime_root: &Path,
    namespace: &str,
    channel: u64,
    budget: Budget,
) -> Result<Option<(ChannelSettlement, String)>, StoreError> {
    let (_runtime, slot) = reserve_slot(root, runtime_root, namespace, channel)?;
    match slot.0.canonicalize() {
        Ok(canonical) if canonical != slot.0 => return Err(StoreError::ForeignRoot),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(StoreError::Unreadable(error.to_string())),
    }
    let Some((envelope, size)) = load_existing(&slot.0, namespace, channel)? else {
        return Ok(None);
    };
    if envelope.epoch == 0
        || match &envelope.state.migration_drain {
            Some(frozen) => size as u64 > frozen.quota,
            None => !budget.normal(&envelope.state, size as u128),
        }
    {
        return Err(StoreError::Corrupt(
            "native boot obligations exceed the stored budget".into(),
        ));
    }
    Ok(Some((
        ChannelSettlement {
            channel,
            epoch: envelope.epoch,
            budget,
            issued: envelope.state.revision,
            committed: envelope.state,
            pending: None,
        },
        envelope.digest,
    )))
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

fn write(root: &Path, path: &Path, bytes: &str) -> Result<FlushStatus, String> {
    let context = AtomicWriteContext::new("native-settlement").durable_root(root);
    critical_publish_status(path, bytes, context)
}

fn confirmed(written: Result<FlushStatus, String>) -> Result<(), StoreError> {
    match written {
        Ok(FlushStatus::SyncFailed { error, .. }) => Err(StoreError::Unconfirmed(error)),
        Ok(FlushStatus::UnflushedPlatform) => {
            Err(StoreError::Unconfirmed("directory sync unsupported".into()))
        }
        Ok(FlushStatus::Flushed) => Ok(()),
        Err(error) => Err(StoreError::PublishFailed(error)),
    }
}

fn digest(state: &State) -> Result<String, String> {
    let bytes = serde_json::to_vec(state).map_err(|error| error.to_string())?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

fn encode(namespace: &str, channel: u64, epoch: u64, state: &State) -> Result<String, String> {
    let envelope = Envelope {
        format: FORMAT,
        namespace: namespace.into(),
        channel,
        epoch,
        digest: digest(state)?,
        state,
    };
    serde_json::to_string(&envelope).map_err(|error| error.to_string())
}

fn opening_snapshot(
    namespace: &str,
    settlement: &mut ChannelSettlement,
) -> Result<String, StoreError> {
    let (channel, epoch) = (settlement.channel, settlement.epoch);
    let state = &mut settlement.committed;
    let snapshot =
        |state: &State| encode(namespace, channel, epoch, state).map_err(StoreError::PublishFailed);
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
    initial_import: bool,
) -> Result<String, StoreError> {
    let (channel, epoch, budget) = (settlement.channel, settlement.epoch, settlement.budget);
    let state = settlement
        .pending
        .as_mut()
        .ok_or_else(|| StoreError::PublishFailed("candidate missing".into()))?;
    let snapshot =
        |state: &State| encode(namespace, channel, epoch, state).map_err(StoreError::PublishFailed);
    if initial_import && state.migration_drain.is_none() {
        let bytes = snapshot(state)?;
        if budget.normal(state, bytes.len() as u128) {
            return Ok(bytes);
        }
        let frozen =
            MigrationDrain::freeze(state, bytes.len()).map_err(StoreError::PublishFailed)?;
        let quota = frozen.quota;
        state.migration_drain = Some(frozen);
        let bytes = snapshot(state)?;
        return if bytes.len() as u64 <= quota {
            Ok(bytes)
        } else {
            Err(StoreError::Refused(Refusal::OverBudget))
        };
    }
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
    path: &Path,
    namespace: &str,
    channel: u64,
    budget: Budget,
) -> Result<ChannelSettlement, StoreError> {
    let Some((envelope, _)) = load_existing(path, namespace, channel)? else {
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
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(StoreError::Unreadable(error.to_string())),
    };
    let envelope: Envelope<State> =
        serde_json::from_str(&raw).map_err(|error| StoreError::Corrupt(error.to_string()))?;
    if envelope.format != FORMAT
        || envelope.namespace != namespace
        || envelope.channel != channel
        || envelope.digest != digest(&envelope.state).map_err(StoreError::Corrupt)?
    {
        return Err(StoreError::Corrupt(
            "native settlement envelope mismatch".into(),
        ));
    }
    Ok(Some((envelope, raw.len())))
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
