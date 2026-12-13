use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot;

use super::{ChannelStore, StoreError, store};

use store::BootStamp;

#[derive(Clone, serde::Deserialize, serde::Serialize)]
struct Activation {
    namespace: String,
    lineage: uuid::Uuid,
}

fn encode_manifest<T: serde::Serialize>(manifest: &T) -> Result<String, StoreError> {
    let payload = serde_json::to_string(manifest)
        .map_err(|error| StoreError::PublishFailed(error.to_string()))?;
    let digest = blake3::hash(payload.as_bytes()).to_hex().to_string();
    serde_json::to_string(&(payload, digest))
        .map_err(|error| StoreError::PublishFailed(error.to_string()))
}

fn decode_manifest<T: serde::de::DeserializeOwned>(bytes: &str) -> Result<T, StoreError> {
    let malformed = || StoreError::Corrupt("native activation manifest invalid".into());
    let (payload, digest): (String, String) =
        serde_json::from_str(bytes).map_err(|_| malformed())?;
    if blake3::hash(payload.as_bytes()).to_hex().as_str() != digest {
        return Err(malformed());
    }
    serde_json::from_str(&payload).map_err(|_| malformed())
}

impl Activation {
    fn decode(bytes: &str, namespace: &str) -> Result<Self, StoreError> {
        let activation: Self = decode_manifest(bytes)?;
        if activation.namespace != namespace || activation.lineage.is_nil() {
            return Err(StoreError::Corrupt(
                "native activation namespace mismatch".into(),
            ));
        }
        Ok(activation)
    }
}

#[derive(Clone)]
pub struct ActivationRoot {
    root: OwnedRuntimeRoot,
    runtime: PathBuf,
    directory: PathBuf,
    active: Activation,
    _slot: Arc<store::Slot>,
}

impl ActivationRoot {
    pub fn activate(
        root: &OwnedRuntimeRoot,
        runtime: &Path,
        namespace: &str,
        first_check: impl FnOnce() -> Result<(), String>,
    ) -> Result<Self, StoreError> {
        if namespace.split_once('/').is_none() {
            return Err(StoreError::InvalidNamespace);
        }
        let (runtime, directory) = store::namespace_dir(root, runtime, namespace)?;
        let manifest = directory.join("activation");
        let slot = store::reserve_path(manifest.clone())?;
        let active = match store::read_owned(&manifest)? {
            Some(raw) => Activation::decode(&raw, namespace)?,
            None => {
                first_check().map_err(StoreError::Reservation)?;
                if !channel_files(&directory)?.is_empty() {
                    return Err(StoreError::Corrupt(
                        "native channel state has no activation".into(),
                    ));
                }
                Activation {
                    namespace: namespace.into(),
                    lineage: uuid::Uuid::new_v4(),
                }
            }
        };
        store::confirmed(store::write(
            &runtime,
            &manifest,
            &encode_manifest(&active)?,
        ))?;
        Ok(Self {
            root: root.clone(),
            runtime,
            directory,
            active,
            _slot: slot,
        })
    }

    pub fn namespace(&self) -> &str {
        &self.active.namespace
    }

    pub fn channels(&self) -> Result<Vec<u64>, StoreError> {
        Ok(channel_files(&self.directory)?.into_iter().collect())
    }

    pub fn source_lock_key(&self, source: &super::SourceId) -> String {
        let key = format!("{}\0{}", self.runtime.display(), source.ino);
        format!("native-source-bind:{}", blake3::hash(key.as_bytes()))
    }

    pub fn source_route(
        &self,
        source: &super::SourceId,
        device: u64,
    ) -> Result<Option<(super::SourceId, super::SourceRoute)>, StoreError> {
        let mut latest = None::<(super::SourceId, super::SourceRoute)>;
        self.visit_namespaces(|active, dir| {
            for channel in channel_files(dir)? {
                let stamp = read_channel_stamp(dir, &active.namespace, channel)?;
                let path = dir.join(format!("{channel}.json"));
                let Some((key, route)) = store::source_route(
                    &path,
                    &active.namespace,
                    channel,
                    active.lineage,
                    stamp.as_ref(),
                    source,
                    device,
                )?
                else {
                    continue;
                };
                if route.binding.namespace != active.namespace || route.binding.channel != channel {
                    return Err(StoreError::Corrupt(
                        "native source owner scope mismatch".into(),
                    ));
                }
                if let Some((_, old)) = &latest {
                    if old.serial == route.serial {
                        return Err(StoreError::Corrupt(
                            "native source ownership ambiguous".into(),
                        ));
                    }
                    if old.serial > route.serial {
                        continue;
                    }
                }
                latest = Some((key, route));
            }
            Ok(())
        })?;
        Ok(latest)
    }

    pub fn protected_channels(&self) -> Result<BTreeSet<u64>, StoreError> {
        let mut protected = BTreeSet::new();
        self.visit_namespaces(|active, dir| self.protect(active, dir, &mut protected))?;
        Ok(protected)
    }

    fn visit_namespaces(
        &self,
        mut visit: impl FnMut(&Activation, &Path) -> Result<(), StoreError>,
    ) -> Result<(), StoreError> {
        visit(&self.active, &self.directory)?;
        let (provider, _) = self
            .namespace()
            .split_once('/')
            .ok_or(StoreError::InvalidNamespace)?;
        let prefix = format!("{provider}~");
        let directory = self.directory.parent().ok_or(StoreError::ForeignRoot)?;
        for entry in std::fs::read_dir(directory)
            .map_err(|error| StoreError::Unreadable(error.to_string()))?
        {
            let entry = entry.map_err(|error| StoreError::Unreadable(error.to_string()))?;
            let name = entry.file_name();
            let Some(token) = name.to_str().and_then(|name| name.strip_prefix(&prefix)) else {
                continue;
            };
            let sibling = format!("{provider}/{token}");
            if sibling == self.namespace() {
                continue;
            }
            let (_, dir) = store::namespace_dir(&self.root, &self.runtime, &sibling)?;
            if let Some(raw) = store::read_owned(&dir.join("activation"))? {
                visit(&Activation::decode(&raw, &sibling)?, &dir)?;
            } else if !channel_files(&dir)?.is_empty() {
                return Err(StoreError::Corrupt(
                    "native channel state has no activation".into(),
                ));
            }
        }
        Ok(())
    }

    fn protect(
        &self,
        active: &Activation,
        dir: &Path,
        protected: &mut BTreeSet<u64>,
    ) -> Result<(), StoreError> {
        for channel in channel_files(dir)? {
            let keep = match read_channel_stamp(dir, &active.namespace, channel) {
                Ok(Some(stamp)) => store::protected_projection(
                    &self.root,
                    &self.runtime,
                    &active.namespace,
                    channel,
                    active.lineage,
                    &stamp,
                ),
                _ => Ok(true),
            };
            if !matches!(keep, Ok(false)) {
                protected.insert(channel);
            }
        }
        Ok(())
    }

    pub fn open(&self, channel: u64) -> Result<ChannelStore, StoreError> {
        if channel == 0 {
            return Err(StoreError::InvalidNamespace);
        }
        let previous = read_channel_stamp(&self.directory, self.namespace(), channel)?;
        let (store, digest) = store::ChannelStore::open_activated(
            &self.root,
            &self.runtime,
            self.namespace(),
            channel,
            self.active.lineage,
            previous.as_ref(),
        )?;
        if previous.is_none() {
            let stamp = BootStamp {
                namespace: self.namespace().to_owned(),
                channel,
                epoch: store.settlement().epoch(),
                revision: store.settlement().revision(),
                digest,
            };
            store::confirmed(store::write(
                &self.runtime,
                &channel_stamp_path(&self.directory, channel),
                &encode_manifest(&stamp)?,
            ))?;
        }
        Ok(store)
    }
}

fn channel_stamp_path(dir: &Path, channel: u64) -> PathBuf {
    dir.join(format!("{channel}.active"))
}

#[cfg(unix)]
pub fn claims_projection(
    runtime: &Path,
    channel: u64,
    episode: (u64, u64, &str),
    execution: Option<&str>,
) -> Result<bool, StoreError> {
    let root = runtime.join("native-settlement");
    match std::fs::symlink_metadata(&root) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err(StoreError::ForeignRoot),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(StoreError::Unreadable(error.to_string())),
    }
    for entry in std::fs::read_dir(root).map_err(|e| StoreError::Unreadable(e.to_string()))? {
        let entry = entry.map_err(|e| StoreError::Unreadable(e.to_string()))?;
        let name = entry.file_name();
        let Some(token) = name.to_str().and_then(|name| name.strip_prefix("claude~")) else {
            continue;
        };
        let dir = entry.path();
        let namespace = format!("claude/{token}");
        let snapshot = dir.join(format!("{channel}.json"));
        let stamp = read_channel_stamp(&dir, &namespace, channel)?;
        if stamp.is_none() && store::read_owned(&snapshot)?.is_none() {
            continue;
        }
        let manifest = store::read_owned(&dir.join("activation"))?
            .ok_or_else(|| StoreError::Corrupt("native projection activation missing".into()))?;
        let active = Activation::decode(&manifest, &namespace)?;
        let stamp =
            stamp.ok_or_else(|| StoreError::Corrupt("native projection stamp missing".into()))?;
        if store::claims_projection(
            &snapshot,
            &namespace,
            channel,
            active.lineage,
            &stamp,
            episode,
            execution,
        )? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn read_channel_stamp(
    dir: &Path,
    namespace: &str,
    channel: u64,
) -> Result<Option<BootStamp>, StoreError> {
    let Some(bytes) = store::read_owned(&channel_stamp_path(dir, channel))? else {
        return Ok(None);
    };
    let stamp: BootStamp = decode_manifest(&bytes)?;
    if stamp.namespace != namespace
        || stamp.channel != channel
        || stamp.epoch == 0
        || stamp.revision != 0
        || stamp.digest.len() != 64
    {
        return Err(StoreError::Corrupt(
            "native channel activation mismatch".into(),
        ));
    }
    Ok(Some(stamp))
}

fn channel_files(dir: &Path) -> Result<BTreeSet<u64>, StoreError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(StoreError::Unreadable(error.to_string())),
    };
    let mut channels = BTreeSet::new();
    for entry in entries {
        let path = entry
            .map_err(|error| StoreError::Unreadable(error.to_string()))?
            .path();
        if !matches!(
            path.extension().and_then(|extension| extension.to_str()),
            Some("json" | "active")
        ) {
            continue;
        }
        let id = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| {
                stem.parse::<u64>()
                    .ok()
                    .filter(|id| *id > 0 && id.to_string() == stem)
            })
            .ok_or_else(|| StoreError::Corrupt("native channel file name invalid".into()))?;
        channels.insert(id);
    }
    Ok(channels)
}

pub fn legacy_queue_quiescent(
    root: &OwnedRuntimeRoot,
    runtime: &Path,
    namespace: &str,
    complete: &[(u64, serde_json::Value)],
    writer_live: impl Fn(u64) -> bool,
) -> Result<(), String> {
    use crate::services::turn_orchestrator::queued_head::{
        HeadPhase,
        compat::{self, SnapshotRead},
        v2::sources::identity,
        v2_types::{AttemptRef, BindAt, RetainedDisposition},
    };

    let (runtime, _) =
        store::namespace_dir(root, runtime, namespace).map_err(|error| format!("{error:?}"))?;
    let (provider, token) = namespace
        .split_once('/')
        .ok_or("native queue namespace invalid")?;
    let dir = runtime
        .join("runtime/discord_pending_queue")
        .join(provider)
        .join(token);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) if dir.canonicalize().is_ok_and(|path| path == dir) => entries,
        Ok(_) => return Err("native queue directory escaped its owner".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            for parent in dir
                .ancestors()
                .take_while(|path| *path != runtime.as_path())
            {
                match std::fs::symlink_metadata(parent) {
                    Ok(metadata) if !metadata.is_dir() => {
                        return Err("native queue directory escaped its owner".into());
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.to_string()),
                }
            }
            return Ok(());
        }
        Err(error) => return Err(error.to_string()),
    };
    for entry in entries {
        let path = entry.map_err(|error| error.to_string())?.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let channel = path
            .file_stem()
            .and_then(|name| name.to_str())
            .and_then(|name| {
                name.parse::<u64>()
                    .ok()
                    .filter(|id| *id > 0 && id.to_string() == name)
            })
            .ok_or("native queue channel invalid")?;
        if writer_live(channel) {
            return Err(format!("native queue writer still holds channel {channel}"));
        }
        let raw = store::read_owned(&path)
            .map_err(|error| format!("{error:?}"))?
            .ok_or("native queue vanished")?;
        let queue = compat::inspect(&raw)?;
        let outstanding = match queue {
            SnapshotRead::Legacy(items, meta) => {
                items
                    .iter()
                    .any(|item| item.channel_id.is_some_and(|id| id != channel))
                    || meta.is_some_and(|meta| meta.head_injection.is_some())
            }
            SnapshotRead::ReadOnlyV2(queue) => {
                let unsettled_attempt = queue.head_injection.as_ref().is_some_and(|head| {
                    head.phase != HeadPhase::Reserved
                        || head.identity != identity(&head.original)
                        || head
                            .members()
                            .any(|item| item.channel_id.is_some_and(|id| id != channel))
                });
                let unsettled_retained = queue.retained_inputs.iter().any(|record| {
                    if record.owed_to_owner()
                        || record.input.identity != identity(&record.input.original)
                        || record
                            .input
                            .members()
                            .any(|item| item.channel_id.is_some_and(|id| id != channel))
                    {
                        return true;
                    }
                    if matches!(
                        record.disposition,
                        Some(RetainedDisposition::KnownNotSent | RetainedDisposition::OpaqueUnsent),
                    ) {
                        return false;
                    }
                    let Some(attempt) = &record.input.attempt else {
                        return true;
                    };
                    let key = serde_json::to_value(AttemptRef {
                        identity: record.input.identity.clone(),
                        attempt: attempt.clone(),
                    });
                    !key.is_ok_and(|key| {
                        complete
                            .iter()
                            .any(|(saved, found)| *saved == channel && *found == key)
                    })
                });
                queue
                    .namespace
                    .as_deref()
                    .is_some_and(|saved| saved != namespace)
                    || queue
                        .items
                        .iter()
                        .any(|item| item.channel_id.is_some_and(|id| id != channel))
                    || unsettled_attempt
                    || unsettled_retained
                    || !queue.source_bindings.is_empty()
                    || queue
                        .terminal_identities
                        .iter()
                        .any(|terminal| terminal.native_attempt.is_some())
                    || !queue.owed_drop_receipts.is_empty()
                    || queue.unfinished_handoff.is_some()
                    || queue.effort_restart.is_some()
                    || queue.rotation.is_some()
                    || queue
                        .hold_notices
                        .iter()
                        .any(|notice| notice.pending.is_some())
                    || queue
                        .refused_inputs
                        .iter()
                        .any(|input| !input.notice.enqueued)
                    || queue
                        .refused_fronts
                        .iter()
                        .any(|input| !input.notice.enqueued)
                    || queue
                        .routine_withdrawals
                        .values()
                        .any(|effect| effect.unconfirmed)
                    || queue.admission_binds.iter().any(|bind| match &bind.at {
                        BindAt::Queued { index, .. } => *index >= queue.items.len(),
                        BindAt::Settled { .. } => false,
                        BindAt::Opaque => true,
                        BindAt::Attempt { identity, attempt } => {
                            !queue
                                .retained_inputs
                                .iter()
                                .any(|input| input.closes_bind(identity, attempt))
                                && !queue.head_injection.as_ref().is_some_and(|head| {
                                    head.phase == HeadPhase::Reserved
                                        && head.identity == *identity
                                        && head.attempt.as_ref() == Some(attempt)
                                })
                        }
                    })
            }
        };
        if outstanding {
            return Err(format!(
                "legacy native queue still owes work in channel {channel}"
            ));
        }
        confirm_legacy_file(&runtime, &path)?;
    }
    Ok(())
}

pub fn confirm_legacy_file(runtime: &Path, path: &Path) -> Result<(), String> {
    use crate::services::discord::runtime_store::durable_publish::{
        FlushStatus, flush_chain_before_publish,
    };
    if !path.starts_with(runtime) || path.canonicalize().map_err(|error| error.to_string())? != path
    {
        return Err("legacy native authority escaped its root".into());
    }
    let held = same_file::Handle::from_path(path).map_err(|error| error.to_string())?;
    let file = held.as_file();
    if !file
        .metadata()
        .map_err(|error| error.to_string())?
        .is_file()
    {
        return Err("legacy native authority is not a regular file".into());
    }
    file.sync_all().map_err(|error| error.to_string())?;
    if same_file::Handle::from_path(path).map_err(|error| error.to_string())? != held {
        return Err("legacy native authority changed during confirmation".into());
    }
    match flush_chain_before_publish(runtime, path) {
        FlushStatus::Flushed => Ok(()),
        failure => Err(format!("legacy native authority not durable: {failure:?}")),
    }
}
