use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot;

use super::{ChannelStore, StoreError, store};

use store::BootStamp;

fn unconfirmed(error: std::io::Error) -> StoreError {
    StoreError::Unconfirmed(error.to_string())
}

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
                    return Err(StoreError::Reservation(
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
    ) -> Result<Self, StoreError> {
        if namespace.split_once('/').is_none() {
            return Err(StoreError::InvalidNamespace);
        }
        let (runtime, directory) = store::namespace_dir(root, runtime, namespace)?;
        let manifest = directory.join("activation");
        let slot = store::reserve_path(manifest.clone())?;
        let existing = store::read_owned(&manifest)?;
        let active = match &existing {
            Some(raw) => {
                let active = Activation::decode(raw, namespace)?;
                reject_staged_handover(&runtime, &directory, &active)?;
                active
            }
            None => {
                if !channel_files(&directory)?.is_empty() {
                    return Err(StoreError::Corrupt(
                        "native channel state has no activation".into(),
                    ));
                }
                reject_unmigrated(&runtime, namespace)?;
                Activation {
                    namespace: namespace.into(),
                    lineage: uuid::Uuid::new_v4(),
                }
            }
        };
        let owner = Self {
            root: root.clone(),
            runtime,
            directory,
            active,
            _slot: slot,
        };
        let encoded = encode_manifest(&owner.active)?;
        store::confirmed(store::write(&owner.runtime, &manifest, &encoded))?;
        Ok(owner)
    }

    pub fn namespace(&self) -> &str {
        &self.active.namespace
    }

    pub fn channels(&self) -> Result<Vec<u64>, StoreError> {
        Ok(channel_files(&self.directory)?.into_iter().collect())
    }

    pub fn has_active_turn(&self, channel: u64) -> Result<bool, StoreError> {
        let namespace = self.namespace();
        let stamp = read_channel_stamp(&self.directory, namespace, channel)?;
        store::any_projected_attempt(
            &self.directory.join(format!("{channel}.json")),
            namespace,
            channel,
            self.active.lineage,
            stamp.as_ref(),
            |attempt| attempt.phase.holds_turn(),
        )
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
                || serial < current.serial
                || (serial == current.serial && current.channel != binding.channel)
            {
                return Err(StoreError::Reservation(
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
            return Err(StoreError::Reservation(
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
        if address.namespace != self.namespace() {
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
                route.binding.channel != channel || route.binding.namespace != self.namespace()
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

    pub fn open(&self, channel: u64) -> Result<ChannelStore, StoreError> {
        if channel == 0 {
            return Err(StoreError::InvalidNamespace);
        }
        let previous = read_channel_stamp(&self.directory, self.namespace(), channel)?;
        let (store, digest) = ChannelStore::open_inner(
            &self.root,
            &self.runtime,
            self.namespace(),
            channel,
            super::Budget::default(),
            Some((self.active.lineage, previous.as_ref())),
        )?;
        if previous.is_none() {
            self.stamp(store.settlement(), digest)?;
        }
        Ok(store)
    }

    fn stamp(&self, state: &super::ChannelSettlement, digest: String) -> Result<(), StoreError> {
        let channel = state.channel();
        let stamp = BootStamp {
            namespace: self.namespace().to_owned(),
            channel,
            epoch: state.epoch(),
            revision: state.revision(),
            digest,
        };
        store::confirmed(store::write(
            &self.runtime,
            &channel_stamp_path(&self.directory, channel),
            &encode_manifest(&stamp)?,
        ))
    }
}

fn channel_stamp_path(dir: &Path, channel: u64) -> PathBuf {
    dir.join(format!("{channel}.active"))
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
        || stamp.digest.len() != 64
    {
        return Err(StoreError::Corrupt(
            "native channel activation mismatch".into(),
        ));
    }
    Ok(Some(stamp))
}

fn channel_number(path: &Path) -> Result<u64, StoreError> {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .and_then(|stem| {
            stem.parse::<u64>()
                .ok()
                .filter(|id| *id > 0 && id.to_string() == stem)
        })
        .ok_or_else(|| StoreError::Corrupt("native channel file name invalid".into()))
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
        channels.insert(channel_number(&path)?);
    }
    Ok(channels)
}

fn reject_staged_handover(
    runtime: &Path,
    directory: &Path,
    active: &Activation,
) -> Result<(), StoreError> {
    let stage = directory.join(active.lineage.to_string());
    store::check_directory(runtime, &stage)?;
    let entries = match std::fs::read_dir(stage) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(unconfirmed(error)),
    };
    for entry in entries {
        if entry
            .map_err(unconfirmed)?
            .path()
            .extension()
            .is_some_and(|ext| ext == "queue")
        {
            return Err(StoreError::Corrupt(
                "native activation has an unfinished legacy handover".into(),
            ));
        }
    }
    Ok(())
}

fn reject_unmigrated(runtime: &Path, namespace: &str) -> Result<(), StoreError> {
    use crate::services::turn_orchestrator::queued_head::v2::sources;
    if !namespace.starts_with("claude/") {
        return Ok(());
    }
    let custody = runtime.join("runtime/discord_custody");
    store::check_directory(runtime, &custody)?;
    if custody.try_exists().map_err(unconfirmed)? {
        return Err(StoreError::Corrupt(
            "native activation missing while legacy custody remains".into(),
        ));
    }
    let dir = runtime
        .join("runtime/discord_pending_queue")
        .join(namespace);
    store::check_directory(runtime, &dir)?;
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(unconfirmed(error)),
    };
    for entry in entries {
        let path = entry.map_err(unconfirmed)?.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let channel = channel_number(&path)?;
        let raw = store::read_owned(&path)?
            .ok_or_else(|| StoreError::Unconfirmed("native queue vanished".into()))?;
        let queue = sources::restore(&raw, namespace).map_err(StoreError::Reservation)?;
        if queue
            .items
            .iter()
            .chain(queue.head_injection.iter().flat_map(|head| head.members()))
            .chain(
                queue
                    .retained_inputs
                    .iter()
                    .flat_map(|held| held.input.members()),
            )
            .any(|item| item.channel_id.is_some_and(|id| id != channel))
        {
            return Err(StoreError::Corrupt("legacy queue channel mismatch".into()));
        }
        if queue
            .head_injection
            .as_ref()
            .is_some_and(|head| head.has_native_intent())
            || !queue.source_bindings.is_empty()
            || queue
                .retained_inputs
                .iter()
                .any(|input| input.native_held())
        {
            return Err(StoreError::Corrupt(
                "native activation missing while an unresolved legacy input remains".into(),
            ));
        }
        store::confirm_legacy_file(runtime, &path)?;
    }
    Ok(())
}
