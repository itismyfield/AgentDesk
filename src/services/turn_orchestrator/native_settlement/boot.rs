use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot;

use super::{ChannelStore, StoreError, store};

use store::BootStamp;
pub use store::confirm_legacy_file;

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

#[derive(serde::Deserialize, serde::Serialize)]
struct SourceAddress {
    path: String,
    file: [u64; 2],
    session: String,
    namespace: String,
    channel: u64,
    serial: u64,
}

fn find_address(
    addresses: &[SourceAddress],
    source: &super::SourceId,
    device: u64,
    session: &str,
) -> Result<Option<usize>, StoreError> {
    use std::os::unix::fs::MetadataExt;
    let file = [device, source.ino];
    for address in addresses {
        if address.session != session && address.file == file {
            match std::fs::metadata(&address.path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Ok(metadata) if [metadata.dev(), metadata.ino()] != file => {}
                _ => {
                    return Err(StoreError::Corrupt(
                        "native source is owned by another session".into(),
                    ));
                }
            }
        }
    }
    let mut matching = addresses.iter().enumerate().filter(|(_, address)| {
        address.session == session && (address.path == source.path || address.file == file)
    });
    let found = matching.next();
    if matching.next().is_some() || found.is_some_and(|(_, address)| address.file != file) {
        return Err(StoreError::Corrupt(
            "native source address ambiguous".into(),
        ));
    }
    Ok(found.map(|(index, _)| index))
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
        first_check: impl FnOnce() -> Result<(), StoreError>,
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
                first_check()?;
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

    fn source_addresses(
        &self,
        source: &super::SourceId,
    ) -> Result<(PathBuf, Vec<SourceAddress>), StoreError> {
        let (_, dir) = store::namespace_dir(&self.root, &self.runtime, "source-addresses")?;
        let path = dir.join(format!("{}", source.ino));
        let addresses = store::read_owned(&path)?
            .map(|raw| decode_manifest(&raw))
            .transpose()?
            .unwrap_or_default();
        Ok((path, addresses))
    }

    pub fn pin_source_address(
        &self,
        source: &super::SourceId,
        device: u64,
        binding: &super::SourceBinding,
        serial: u64,
    ) -> Result<(), StoreError> {
        let (path, mut addresses) = self.source_addresses(source)?;
        if binding.namespace != self.namespace()
            || binding.channel == 0
            || binding.file != [device, source.ino]
        {
            return Err(StoreError::InvalidNamespace);
        }
        if let Some(index) = find_address(&addresses, source, device, &binding.session)? {
            let current = &mut addresses[index];
            if current.namespace != binding.namespace
                || current.session != binding.session
                || serial < current.serial
                || (serial == current.serial && current.channel != binding.channel)
            {
                return Err(StoreError::Corrupt(
                    "native source address regressed".into(),
                ));
            }
            if serial == current.serial {
                return Ok(());
            }
            current.channel = binding.channel;
            current.serial = serial;
        } else if serial == 1 && addresses.len() < 8 {
            addresses.push(SourceAddress {
                path: source.path.clone(),
                file: binding.file,
                session: binding.session.clone(),
                namespace: binding.namespace.clone(),
                channel: binding.channel,
                serial,
            });
        } else {
            return Err(StoreError::Corrupt(
                "native source address missing or full".into(),
            ));
        }
        store::confirmed(store::write(
            &self.runtime,
            &path,
            &encode_manifest(&addresses)?,
        ))
    }

    pub fn source_route(
        &self,
        source: &super::SourceId,
        device: u64,
        session: &str,
    ) -> Result<Option<(super::SourceId, super::SourceRoute)>, StoreError> {
        let (_, addresses) = self.source_addresses(source)?;
        let Some(index) = find_address(&addresses, source, device, session)? else {
            return Ok(None);
        };
        let address = &addresses[index];
        if address.namespace != self.namespace() || address.session != session {
            return Err(StoreError::Corrupt(
                "native source is owned by another namespace or session".into(),
            ));
        }
        let read = |channel| {
            let stamp = read_channel_stamp(&self.directory, self.namespace(), channel)?;
            let stored = store::source_route(
                &self.directory.join(format!("{channel}.json")),
                self.namespace(),
                channel,
                self.active.lineage,
                stamp.as_ref(),
                source,
                (device, session),
            )?;
            if stored.as_ref().is_some_and(|(_, route)| {
                route.binding.channel != channel
                    || route.binding.namespace != self.namespace()
                    || route.binding.session != session
            }) {
                return Err(StoreError::Corrupt(
                    "native source owner scope mismatch".into(),
                ));
            }
            Ok(stored)
        };
        let Some((key, route)) = read(address.channel)? else {
            return if address.serial == 1 {
                Ok(None)
            } else {
                Err(StoreError::Corrupt(
                    "native pinned predecessor missing".into(),
                ))
            };
        };
        if route.serial != address.serial {
            return Err(StoreError::Corrupt(
                "native source predecessor mismatch".into(),
            ));
        }
        if let Some(release) = &route.release {
            if !release.valid() || release.from != route.binding || release.serial != route.serial {
                return Err(StoreError::Corrupt("native source release mismatch".into()));
            }
            if let Some(next) = read(release.to.channel)?
                && !(next.1.serial < release.serial && next.1.release.is_some())
            {
                return if next.1.from.as_ref() == Some(release)
                    && release.serial.checked_add(1) == Some(next.1.serial)
                    && next.1.release.is_none()
                {
                    Ok(Some(next))
                } else {
                    Err(StoreError::Corrupt(
                        "native source successor mismatch".into(),
                    ))
                };
            }
        }
        Ok(Some((key, route)))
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

pub fn claims_projection(
    runtime: &Path,
    token_hash: &str,
    channel: u64,
    episode: (u64, u64, &str),
    execution: Option<&str>,
) -> Result<bool, StoreError> {
    if token_hash.is_empty()
        || !token_hash
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(StoreError::InvalidNamespace);
    }
    let root = runtime.join("native-settlement");
    let dir = root.join(format!("claude~{token_hash}"));
    for parent in [&root, &dir] {
        match std::fs::symlink_metadata(parent) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(StoreError::ForeignRoot),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(StoreError::Unreadable(error.to_string())),
        }
    }
    let namespace = format!("claude/{token_hash}");
    let snapshot = dir.join(format!("{channel}.json"));
    let stamp = read_channel_stamp(&dir, &namespace, channel)?;
    if stamp.is_none()
        && matches!(std::fs::symlink_metadata(&snapshot), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        return Ok(false);
    }
    let manifest = store::read_owned(&dir.join("activation"))?
        .ok_or_else(|| StoreError::Corrupt("native projection activation missing".into()))?;
    let active = Activation::decode(&manifest, &namespace)?;
    store::claims_projection(
        &snapshot,
        &namespace,
        channel,
        active.lineage,
        stamp.as_ref(),
        episode,
        execution,
    )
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
    writer_live: impl Fn(u64) -> bool,
) -> Result<(), StoreError> {
    use crate::services::turn_orchestrator::queued_head::{
        HeadPhase,
        compat::{self, SnapshotRead},
        v2::sources::identity,
        v2_types::BindAt,
    };

    let (runtime, _) = store::namespace_dir(root, runtime, namespace)?;
    let (provider, token) = namespace
        .split_once('/')
        .ok_or(StoreError::InvalidNamespace)?;
    let dir = runtime
        .join("runtime/discord_pending_queue")
        .join(provider)
        .join(token);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) if dir.canonicalize().is_ok_and(|path| path == dir) => entries,
        Ok(_) => {
            return Err(StoreError::Corrupt(
                "native queue directory escaped its owner".into(),
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            for parent in dir
                .ancestors()
                .take_while(|path| *path != runtime.as_path())
            {
                match std::fs::symlink_metadata(parent) {
                    Ok(metadata) if !metadata.is_dir() => {
                        return Err(StoreError::Corrupt(
                            "native queue directory escaped its owner".into(),
                        ));
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(StoreError::Unconfirmed(error.to_string())),
                }
            }
            return Ok(());
        }
        Err(error) => return Err(StoreError::Unconfirmed(error.to_string())),
    };
    for entry in entries {
        let path = entry
            .map_err(|error| StoreError::Unconfirmed(error.to_string()))?
            .path();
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
            .ok_or_else(|| StoreError::Corrupt("native queue channel invalid".into()))?;
        if writer_live(channel) {
            return Err(StoreError::Unconfirmed(format!(
                "native queue writer still holds channel {channel}"
            )));
        }
        let raw = store::read_owned(&path)?
            .ok_or_else(|| StoreError::Unconfirmed("native queue vanished".into()))?;
        let queue = compat::inspect(&raw).map_err(StoreError::Reservation)?;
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
                    record.owed_to_owner()
                        || record.input.identity != identity(&record.input.original)
                        || record
                            .input
                            .members()
                            .any(|item| item.channel_id.is_some_and(|id| id != channel))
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
                    || queue
                        .effort_restart
                        .as_ref()
                        .is_some_and(|intent| intent.pending().is_some())
                    || queue.rotation.as_ref().is_some_and(|intent| {
                        intent
                            .barrier
                            .as_ref()
                            .is_none_or(|barrier| barrier.fenced || barrier.due)
                    })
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
                        BindAt::Opaque => !queue.closes_opaque_bind(&bind.receipt),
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
            return Err(StoreError::Reservation(format!(
                "legacy native queue still owes work in channel {channel}"
            )));
        }
        confirm_legacy_file(&runtime, &path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inode_address_reuse_preserves_old_identity_and_refuses_live_alias() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old.jsonl");
        let new = dir.path().join("new.jsonl");
        std::fs::write(&old, "").unwrap();
        std::fs::hard_link(&old, &new).unwrap();
        let metadata = std::fs::metadata(&new).unwrap();
        let source = crate::services::turn_orchestrator::native_settlement::SourceId {
            path: new.to_str().unwrap().into(),
            ino: metadata.ino(),
        };
        let mut addresses = vec![SourceAddress {
            path: old.to_str().unwrap().into(),
            file: [metadata.dev(), metadata.ino()],
            session: "old".into(),
            namespace: "claude/token".into(),
            channel: 1,
            serial: 1,
        }];
        assert!(matches!(
            find_address(&addresses, &source, metadata.dev(), "new"),
            Err(StoreError::Corrupt(_))
        ));
        std::fs::remove_file(&old).unwrap();
        assert_eq!(
            find_address(&addresses, &source, metadata.dev(), "new").unwrap(),
            None
        );
        addresses.push(SourceAddress {
            path: source.path.clone(),
            file: [metadata.dev(), metadata.ino()],
            session: "new".into(),
            namespace: "claude/token".into(),
            channel: 2,
            serial: 1,
        });
        assert_eq!(
            find_address(&addresses, &source, metadata.dev(), "new").unwrap(),
            Some(1)
        );
        assert!(matches!(
            find_address(&addresses, &source, metadata.dev(), "old"),
            Err(StoreError::Corrupt(_))
        ));
    }
}
