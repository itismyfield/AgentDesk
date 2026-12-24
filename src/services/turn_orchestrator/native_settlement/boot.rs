use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot;

use super::{ChannelStore, StoreError, store};

use crate::services::tui_input::human_frame::history::v2::native;
use store::BootStamp;
pub use store::confirm_legacy_file;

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
    #[cfg(any(test, feature = "test-support"))]
    pub fn activate(
        root: &OwnedRuntimeRoot,
        runtime: &Path,
        namespace: &str,
        first_check: impl FnOnce() -> Result<(), StoreError>,
    ) -> Result<Self, StoreError> {
        Self::activate_with(root, runtime, namespace, |_| first_check())
    }

    pub fn activate_with(
        root: &OwnedRuntimeRoot,
        runtime: &Path,
        namespace: &str,
        first_check: impl FnOnce(&Self) -> Result<(), StoreError>,
    ) -> Result<Self, StoreError> {
        if namespace.split_once('/').is_none() {
            return Err(StoreError::InvalidNamespace);
        }
        let (runtime, directory) = store::namespace_dir(root, runtime, namespace)?;
        let manifest = directory.join("activation");
        let slot = store::reserve_path(manifest.clone())?;
        let existing = store::read_owned(&manifest)?;
        let active = match &existing {
            Some(raw) => Activation::decode(raw, namespace)?,
            None => {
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
        let mut owner = Self {
            root: root.clone(),
            runtime,
            directory,
            active,
            _slot: slot,
        };
        let encoded = encode_manifest(&owner.active)?;
        if existing.is_some() {
            store::confirmed(store::write(&owner.runtime, &manifest, &encoded))?;
        } else {
            let parent = owner.directory.parent().ok_or(StoreError::ForeignRoot)?;
            std::fs::create_dir_all(parent).map_err(unconfirmed)?;
            let stage = tempfile::tempdir_in(parent).map_err(unconfirmed)?;
            let target = std::mem::replace(&mut owner.directory, stage.path().to_owned());
            first_check(&owner)?;
            store::confirmed(store::write(
                &owner.runtime,
                &owner.directory.join("activation"),
                &encoded,
            ))?;
            if target.try_exists().map_err(unconfirmed)?
                && std::fs::read_dir(&target)
                    .map_err(unconfirmed)?
                    .next()
                    .is_some()
            {
                let previous = target.with_file_name(format!(".previous-{}", owner.active.lineage));
                std::fs::rename(&target, previous).map_err(unconfirmed)?;
            }
            std::fs::rename(stage.path(), &target).map_err(unconfirmed)?;
            let _ = stage.keep();
            crate::domain::file_sync::fsync_parent_dir(&target).map_err(unconfirmed)?;
            owner.directory = target;
        }
        owner.publish_legacy_files()?;
        Ok(owner)
    }

    pub fn legacy_root(&self) -> Result<&Path, StoreError> {
        if !self.namespace().starts_with("claude/") {
            return Err(StoreError::InvalidNamespace);
        }
        Ok(&self.runtime)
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
        self.pin_address(source, device, binding, serial, None)
    }

    fn pin_address(
        &self,
        source: &super::SourceId,
        device: u64,
        binding: &super::SourceBinding,
        serial: u64,
        stage: Option<&Path>,
    ) -> Result<(), StoreError> {
        let (mut path, mut addresses) = self.source_addresses(source)?;
        if let Some(stage) = stage {
            path = stage.join(format!("{}.address", source.ino));
            if let Some(raw) = store::read_owned(&path)? {
                addresses = decode_manifest(&raw)?;
            }
        }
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

pub fn claims_projection(
    runtime: &Path,
    token_hash: &str,
    channel: u64,
    episode: (u64, u64, &str),
    execution: Option<crate::domain::human_input::native_source::Execution<'_>>,
) -> Result<bool, StoreError> {
    claims_input(runtime, "claude", token_hash, channel, |attr| {
        attr.owning_episode.as_ref().is_some_and(|stored| {
            (
                stored.user_message_id,
                stored.generation,
                stored.turn_nonce.as_str(),
            ) == episode
        }) && execution.is_none_or(|exec| attr.key.attempt.target.execution() == Some(exec))
    })
}

pub fn claims_input(
    runtime: &Path,
    provider: &str,
    token_hash: &str,
    channel: u64,
    matches: impl Fn(&super::Attribution) -> bool,
) -> Result<bool, StoreError> {
    if !matches!(provider, "claude" | "codex" | "antigravity")
        || token_hash.is_empty()
        || !token_hash
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(StoreError::InvalidNamespace);
    }
    let root = runtime.join("native-settlement");
    let dir = root.join(format!("{provider}~{token_hash}"));
    for parent in [&root, &dir] {
        match std::fs::symlink_metadata(parent) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(StoreError::ForeignRoot),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(StoreError::Unreadable(error.to_string())),
        }
    }
    let namespace = format!("{provider}/{token_hash}");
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
    store::any_projected_attempt(
        &snapshot,
        &namespace,
        channel,
        active.lineage,
        stamp.as_ref(),
        |attempt| {
            !matches!(
                attempt.phase,
                super::AttemptPhase::Retired { .. }
                    | super::AttemptPhase::NotSent { .. }
                    | super::AttemptPhase::Abandoned { .. }
            ) && attempt.attribution.as_deref().is_some_and(&matches)
        },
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

impl ActivationRoot {
    fn legacy_stage(&self) -> PathBuf {
        self.directory.join(self.active.lineage.to_string())
    }

    fn legacy_queue_dir(&self) -> Result<PathBuf, StoreError> {
        let runtime = self.legacy_root()?;
        let dir = runtime
            .join("runtime/discord_pending_queue")
            .join(self.namespace());
        store::check_directory(runtime, &dir)?;
        Ok(dir)
    }

    fn publish_legacy_files(&self) -> Result<(), StoreError> {
        let stage = self.legacy_stage();
        store::check_directory(&self.runtime, &stage)?;
        let files = match std::fs::read_dir(&stage) {
            Ok(files) => files,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(unconfirmed(e)),
        };
        for file in files.collect::<Result<Vec<_>, _>>().map_err(unconfirmed)? {
            let path = file.path();
            let target = match path.extension().and_then(|ext| ext.to_str()) {
                Some("queue") => self
                    .legacy_queue_dir()?
                    .join(format!("{}.json", channel_number(&path)?)),
                Some("address") => {
                    let (_, dir) =
                        store::namespace_dir(&self.root, &self.runtime, "source-addresses")?;
                    std::fs::create_dir_all(&dir).map_err(unconfirmed)?;
                    dir.join(channel_number(&path)?.to_string())
                }
                _ => continue,
            };
            if !file.file_type().map_err(unconfirmed)?.is_file() {
                return Err(StoreError::ForeignRoot);
            }
            std::fs::rename(&path, &target).map_err(unconfirmed)?;
            confirm_legacy_file(&self.runtime, &target)?;
            crate::domain::file_sync::fsync_parent_dir(&path).map_err(unconfirmed)?;
        }
        Ok(())
    }

    pub fn adopt_legacy_queues(
        &self,
        writer_live: impl Fn(u64) -> bool,
        mut candidate: impl FnMut(u64) -> Option<(native::Shared, u64)>,
    ) -> Result<(), StoreError> {
        use crate::services::turn_orchestrator::queued_head::v2::{Owner, sources};
        let runtime = self.legacy_root()?;
        let namespace = self.namespace();
        let dir = self.legacy_queue_dir()?;
        let stage = self.legacy_stage();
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
            if writer_live(channel) {
                return Err(StoreError::Unconfirmed(format!(
                    "native queue writer still holds channel {channel}"
                )));
            }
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
            confirm_legacy_file(runtime, &path)?;
            let transfer = candidate(channel).and_then(|(reg, ordinal)| {
                let key = serde_json::from_value(reg.ticket.key.to_value()).ok()?;
                let followers = queue.legacy_followers(&key)?;
                let inherited =
                    super::ChannelSettlement::inherit_keyed(&reg, &key, &followers, ordinal)?;
                Some((key, inherited))
            });
            if transfer.is_none()
                && queue.head_injection.is_none()
                && queue.source_bindings.is_empty()
            {
                continue;
            }
            let staged = stage.join(format!("{channel}.queue"));
            store::confirmed(store::write(runtime, &staged, &raw))?;
            let mut owner =
                Owner::restore(staged, namespace.into()).map_err(StoreError::Reservation)?;
            let adopted = if let Some((key, (mut state, source, binding))) = transfer {
                match self.pin_address(&source, binding.file[0], &binding, 1, Some(&stage)) {
                    Ok(()) => {
                        let lineage = Some(self.active.lineage);
                        let bytes = store::opening_snapshot(namespace, lineage, &mut state)?;
                        let digest = store::scoped_digest(&state.committed, lineage)
                            .map_err(StoreError::Corrupt)?;
                        store::confirmed(store::write(
                            runtime,
                            &self.directory.join(format!("{channel}.json")),
                            &bytes,
                        ))?;
                        self.stamp(&state, digest)?;
                        Some(key)
                    }
                    Err(StoreError::Reservation(_)) => None,
                    Err(error) => return Err(error),
                }
            } else {
                None
            };
            owner
                .adopt_legacy(adopted.as_ref())
                .map_err(StoreError::Reservation)?;
        }
        Ok(())
    }
}
