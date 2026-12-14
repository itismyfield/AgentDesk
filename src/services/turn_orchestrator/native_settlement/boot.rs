use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot;

use super::{AttemptId, AttemptPhase, Budget, ChannelSettlement, StoreError, store};

#[derive(Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct BootStamp {
    namespace: String,
    channel: u64,
    epoch: u64,
    revision: u64,
    digest: String,
}

pub enum BootActivation<'a> {
    NotCommitted,
    Unconfirmed,
    Committed(&'a BootStamp),
}

pub enum BootChannel {
    ImportPending,
    ImportBlocked,
    Prepared(PreparedBoot),
    Recover(RecoverableBoot),
}

pub struct PreparedBoot {
    root: OwnedRuntimeRoot,
    stamp: BootStamp,
    state: ChannelSettlement,
}

impl PreparedBoot {
    pub fn stamp(&self) -> &BootStamp {
        &self.stamp
    }

    pub fn state(&self) -> &ChannelSettlement {
        &self.state
    }
}

pub struct RecoverableBoot(PreparedBoot);

impl RecoverableBoot {
    pub fn state(&self) -> &ChannelSettlement {
        self.0.state()
    }

    pub fn exact_host_owner(
        &self,
        provider: &str,
        token_hash: &str,
        channel: &str,
        runtime: &Path,
    ) -> bool {
        let stamp = &self.0.stamp;
        stamp.namespace.split_once('/') == Some((provider, token_hash))
            && channel == stamp.channel.to_string()
            && self.0.root.covers(runtime)
    }

    pub fn exact_host_target(
        &self,
        attempt: &AttemptId,
        host: &str,
        owner: &str,
        endpoint: &str,
    ) -> bool {
        self.state()
            .attempt(attempt)
            .and_then(|saved| saved.attribution.as_ref())
            .is_some_and(|saved| {
                let target = &saved.key.attempt.target;
                target.host == host && target.owner == owner && target.root == endpoint
            })
    }

    pub fn exact_execution(
        &self,
        attempt: &AttemptId,
        episode: &crate::domain::human_input::native_source::Episode,
        execution_nonce: &str,
    ) -> bool {
        episode.generation != 0
            && !episode.turn_nonce.is_empty()
            && !execution_nonce.is_empty()
            && self
                .state()
                .attempt(attempt)
                .and_then(|saved| saved.attribution.as_ref())
                .is_some_and(|source| {
                    source.owning_episode.as_ref() == Some(episode)
                        && source.key.attempt.target.execution_nonce == execution_nonce
                })
    }
}

pub fn inspect_channel(
    root: &OwnedRuntimeRoot,
    runtime: &Path,
    namespace: &str,
    channel: u64,
    budget: Budget,
    activation: BootActivation<'_>,
) -> Result<BootChannel, StoreError> {
    if matches!(activation, BootActivation::Unconfirmed) {
        return Ok(BootChannel::ImportBlocked);
    }
    let Some((state, digest)) = store::inspect_boot(root, runtime, namespace, channel, budget)?
    else {
        return Ok(match activation {
            BootActivation::NotCommitted => BootChannel::ImportPending,
            _ => BootChannel::ImportBlocked,
        });
    };
    if state.committed.attempts.iter().any(|(id, input)| {
        matches!(input.phase, AttemptPhase::OutcomeCommitted { .. })
            && !state.committed.effects.contains_key(id)
    }) {
        return Ok(BootChannel::ImportBlocked);
    }
    if let Some(clear) = state.clear_fence()
        && let super::SelectorExpectation::Captured(value) = &clear.fence().selector
    {
        use crate::db::dispatched_sessions::rotation_selector::SelectorSnapshot;
        let Ok(selector) = serde_json::from_value::<SelectorSnapshot>(value.clone()) else {
            return Ok(BootChannel::ImportBlocked);
        };
        if !namespace
            .split_once('/')
            .is_some_and(|(provider, token)| selector.matches_scope(provider, token, channel))
        {
            return Ok(BootChannel::ImportBlocked);
        }
    }
    let stamp = BootStamp {
        namespace: namespace.into(),
        channel,
        epoch: state.epoch(),
        revision: state.revision(),
        digest,
    };
    let prepared = PreparedBoot {
        root: root.clone(),
        stamp,
        state,
    };
    Ok(match activation {
        BootActivation::NotCommitted => BootChannel::Prepared(prepared),
        BootActivation::Committed(expected) if *expected == prepared.stamp => {
            BootChannel::Recover(RecoverableBoot(prepared))
        }
        _ => BootChannel::ImportBlocked,
    })
}

#[derive(serde::Deserialize)]
struct ActiveLineage {
    namespace: String,
    lineage: uuid::Uuid,
}

pub struct RevertRecovery {
    root: Option<OwnedRuntimeRoot>,
    runtime: PathBuf,
    pending: BTreeMap<u64, (uuid::Uuid, store::ActivationStamp)>,
    protected: BTreeSet<u64>,
    legacy: BTreeMap<(u64, String), Vec<serde_json::Value>>,
}

impl RevertRecovery {
    pub fn discover(
        root: Option<&OwnedRuntimeRoot>,
        runtime: &Path,
        namespace: &str,
    ) -> Result<Self, StoreError> {
        let (provider, _) = namespace
            .split_once('/')
            .ok_or(StoreError::InvalidNamespace)?;
        let actual = match runtime.canonicalize() {
            Ok(actual) => actual,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self {
                    root: root.cloned(),
                    runtime: runtime.to_path_buf(),
                    pending: BTreeMap::new(),
                    protected: BTreeSet::new(),
                    legacy: BTreeMap::new(),
                });
            }
            Err(error) => return Err(unreadable(error)),
        };
        let runtime = actual;
        let directory = runtime.join("runtime/native-settlement");
        let mut recovery = Self {
            root: root.cloned(),
            runtime,
            pending: BTreeMap::new(),
            protected: BTreeSet::new(),
            legacy: BTreeMap::new(),
        };
        let Some(entries) = owned_directory(&directory)? else {
            return Ok(recovery);
        };
        let prefix = format!("{provider}~");
        for entry in entries {
            let entry = entry.map_err(unreadable)?;
            let name = entry.file_name();
            let Some(token) = name.to_str().and_then(|name| name.strip_prefix(&prefix)) else {
                continue;
            };
            if token.is_empty()
                || !token
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            {
                return Err(StoreError::InvalidNamespace);
            }
            let scope = format!("{provider}/{token}");
            let dir = entry.path();
            let files = owned_directory(&dir)?.ok_or(StoreError::ForeignRoot)?;
            let mut channels = BTreeSet::new();
            for file in files {
                let file = file.map_err(unreadable)?.path();
                if matches!(
                    file.extension().and_then(|ext| ext.to_str()),
                    Some("json" | "active")
                ) {
                    let channel = file
                        .file_stem()
                        .and_then(|name| name.to_str())
                        .and_then(|name| {
                            name.parse::<u64>()
                                .ok()
                                .filter(|id| *id != 0 && id.to_string() == name)
                        })
                        .ok_or_else(|| corrupt("invalid native channel filename"))?;
                    channels.insert(channel);
                }
            }
            let manifest = store::read_owned(&dir.join("activation"))?;
            let Some(manifest) = manifest else {
                for channel in channels {
                    if store::read_owned(&dir.join(format!("{channel}.active")))?.is_some()
                        || store::unstamped_lineage_unconfirmed(
                            &dir.join(format!("{channel}.json")),
                            &scope,
                            channel,
                            None,
                        )?
                    {
                        return Err(corrupt(
                            "native channel lineage lacks an activation manifest",
                        ));
                    }
                }
                continue;
            };
            let active: ActiveLineage = decode_marker(&manifest)?;
            if active.namespace != scope || active.lineage.is_nil() {
                return Err(corrupt("native activation namespace or lineage changed"));
            }
            let root = recovery
                .root
                .as_ref()
                .filter(|root| root.covers(&recovery.runtime))
                .ok_or(StoreError::ForeignRoot)?;
            for channel in channels {
                let Some(stamp) = store::read_owned(&dir.join(format!("{channel}.active")))? else {
                    if store::unstamped_lineage_unconfirmed(
                        &dir.join(format!("{channel}.json")),
                        &scope,
                        channel,
                        Some(active.lineage),
                    )? {
                        return Err(corrupt("native channel stamp missing"));
                    }
                    continue;
                };
                let stamp: store::ActivationStamp = decode_marker(&stamp)?;
                if stamp.namespace != scope || stamp.channel != channel {
                    return Err(corrupt("native channel stamp scope changed"));
                }
                let (outstanding, keys) =
                    store::inspect_revert_custody(root, &recovery.runtime, &stamp, active.lineage)?;
                if !keys.is_empty() {
                    recovery.legacy.insert((channel, scope.clone()), keys);
                }
                if outstanding {
                    if !recovery.protected.insert(channel) {
                        return Err(corrupt("native revert channel has multiple active scopes"));
                    }
                    if scope == namespace {
                        recovery.pending.insert(channel, (active.lineage, stamp));
                    }
                }
            }
        }
        Ok(recovery)
    }

    pub fn protected(&self) -> &BTreeSet<u64> {
        &self.protected
    }

    pub fn pending(&self) -> impl Iterator<Item = u64> + '_ {
        self.pending.keys().copied()
    }

    pub fn covers_legacy_ticket(
        &self,
        namespace: &str,
        ticket: &crate::domain::human_input::native_source::Ticket,
    ) -> bool {
        self.legacy
            .get(&(ticket.channel_id, namespace.to_owned()))
            .is_some_and(|keys| keys.contains(&ticket.key))
    }

    pub fn reopen(&self, channel: u64) -> Result<super::ChannelStore, StoreError> {
        let (lineage, stamp) = self
            .pending
            .get(&channel)
            .ok_or_else(|| corrupt("native revert channel not discovered"))?;
        let root = self.root.as_ref().ok_or(StoreError::ForeignRoot)?;
        super::ChannelStore::reopen_activated(root, &self.runtime, stamp, *lineage)
    }
}

fn owned_directory(path: &Path) -> Result<Option<std::fs::ReadDir>, StoreError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err(StoreError::ForeignRoot),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(unreadable(error)),
    }
    if path.canonicalize().map_err(unreadable)? != path {
        return Err(StoreError::ForeignRoot);
    }
    std::fs::read_dir(path).map(Some).map_err(unreadable)
}

fn decode_marker<T: serde::de::DeserializeOwned>(bytes: &str) -> Result<T, StoreError> {
    let invalid = || corrupt("native activation marker digest or payload is invalid");
    let (payload, digest): (String, String) = serde_json::from_str(bytes).map_err(|_| invalid())?;
    if blake3::hash(payload.as_bytes()).to_hex().as_str() != digest {
        return Err(invalid());
    }
    serde_json::from_str(&payload).map_err(|_| invalid())
}

fn unreadable(error: std::io::Error) -> StoreError {
    StoreError::Unreadable(error.to_string())
}

fn corrupt(message: &str) -> StoreError {
    StoreError::Corrupt(message.into())
}
