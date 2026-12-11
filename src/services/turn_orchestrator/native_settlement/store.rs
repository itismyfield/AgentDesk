use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::thread::JoinHandle;

use serde::{Deserialize, Serialize};

use super::{Budget, ChannelSettlement, Refusal, SettlementEvent, State};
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

type Worker = JoinHandle<Result<FlushStatus, String>>;

pub struct ChannelStore {
    root: PathBuf,
    namespace: String,
    settlement: ChannelSettlement,
    flight: Option<(u64, Worker)>,
    slot: Slot,
}

impl ChannelStore {
    pub fn open(
        root: &OwnedRuntimeRoot,
        namespace: &str,
        channel: u64,
        budget: Budget,
    ) -> Result<Self, StoreError> {
        let named = namespace
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
        if namespace.is_empty() || !named {
            return Err(StoreError::InvalidNamespace);
        }
        let root = root.path().to_path_buf();
        let path = (root.join("runtime/native-settlement").join(namespace))
            .join(format!("{channel}.json"));
        let mut open = OPEN.lock().unwrap_or_else(|error| error.into_inner());
        if !open.insert(path.clone()) {
            return Err(StoreError::PredecessorLive);
        }
        drop(open);
        let slot = Slot(path);
        let settlement = load(&slot.0, namespace, channel, budget)?;
        Ok(Self {
            root,
            namespace: namespace.into(),
            settlement,
            flight: None,
            slot,
        })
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
        let encoded = match &self.settlement.pending {
            Some(state) => encode(
                &self.namespace,
                self.settlement.channel,
                self.settlement.epoch,
                state,
            ),
            None => Err("candidate missing".into()),
        };
        let (root, path) = (self.root.clone(), self.slot.0.clone());
        let spawned = encoded.and_then(|bytes| publish(root, path, bytes));
        match spawned {
            Ok(worker) => {
                self.flight = Some((revision, worker));
                Ok(Some(revision))
            }
            Err(error) => {
                self.settlement.commit_failed(revision);
                Err(StoreError::PublishFailed(error))
            }
        }
    }

    pub fn wait_commit(&mut self) -> Result<Option<u64>, StoreError> {
        let Some((revision, worker)) = self.flight.take() else {
            return Ok(None);
        };
        match worker.join() {
            Ok(Ok(FlushStatus::SyncFailed { error, .. })) => Err(StoreError::Unconfirmed(error)),
            Ok(Ok(_)) => {
                self.settlement.commit_ack(revision);
                Ok(Some(revision))
            }
            Ok(Err(error)) => {
                self.settlement.commit_failed(revision);
                Err(StoreError::PublishFailed(error))
            }
            Err(_) => Err(StoreError::Unconfirmed("store worker panicked".into())),
        }
    }
}

impl Drop for ChannelStore {
    fn drop(&mut self) {
        if let Some((_, worker)) = self.flight.take() {
            let _ = worker.join();
        }
    }
}

fn publish(root: PathBuf, path: PathBuf, bytes: String) -> Result<Worker, String> {
    std::thread::Builder::new()
        .name("native-settlement-io".into())
        .spawn(move || {
            let context = AtomicWriteContext::new("native-settlement").durable_root(&root);
            critical_publish_status(&path, &bytes, context)
        })
        .map_err(|error| error.to_string())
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

fn load(
    path: &Path,
    namespace: &str,
    channel: u64,
    budget: Budget,
) -> Result<ChannelSettlement, StoreError> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ChannelSettlement::new(channel, 1, budget));
        }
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
    Ok(ChannelSettlement {
        channel,
        epoch: envelope.epoch + 1,
        budget,
        issued: envelope.state.revision,
        committed: envelope.state,
        pending: None,
    })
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
