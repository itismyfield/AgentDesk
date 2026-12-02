//! Path serialization and durability witnesses for queue snapshots.
use crate::services::discord::runtime_store::{
    self, AtomicWriteContext,
    checkpoint_lock::CheckpointLock,
    durable_publish::{FlushStatus, retry_published_status},
};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use super::super::compat::{SnapshotRead, inspect};

pub(in crate::services::turn_orchestrator) struct QueueFile<'a> {
    path: &'a Path,
    root: PathBuf,
    _lock: CheckpointLock,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Identity {
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

pub(in crate::services::turn_orchestrator) struct Observation {
    opened: Option<(File, Identity, String)>,
}

impl Identity {
    fn of(meta: &fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self {
                device: meta.dev(),
                inode: meta.ino(),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = meta;
            Self {}
        }
    }
}

impl Observation {
    pub(in crate::services::turn_orchestrator) fn bytes(&self) -> Option<&str> {
        self.opened.as_ref().map(|(_, _, bytes)| bytes.as_str())
    }

    pub(super) fn identity(&self) -> Option<Identity> {
        self.opened.as_ref().map(|(_, identity, _)| *identity)
    }

    pub(super) fn into_bytes(self) -> Option<String> {
        self.opened.map(|(_, _, bytes)| bytes)
    }
}

pub(in crate::services::turn_orchestrator) fn lock(
    path: &Path,
    create_root: bool,
) -> Result<QueueFile<'_>, String> {
    let root = runtime_store::runtime_root().ok_or("pending queue root unavailable")?;
    let name = path
        .strip_prefix(&root)
        .map_err(|_| "queue path outside runtime root")?;
    if name.as_os_str().is_empty()
        || name
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err("invalid queue path".into());
    }
    if !create_root && !root.try_exists().map_err(|error| error.to_string())? {
        return Err("pending queue root unavailable".into());
    }
    // Every namespace uses the same stable lock location, even when its queue directory is absent.
    let lock_dir = root.join("discord_queue_locks");
    let lock_path = lock_dir.join(hex::encode(Sha256::digest(
        name.as_os_str().as_encoded_bytes(),
    )));
    let lock = CheckpointLock::acquire(&lock_path, true).map_err(|error| error.to_string())?;
    Ok(QueueFile {
        path,
        root,
        _lock: lock,
    })
}

impl QueueFile<'_> {
    pub(in crate::services::turn_orchestrator) fn path(&self) -> &Path {
        self.path
    }

    pub(in crate::services::turn_orchestrator) fn read(&self) -> Result<Observation, String> {
        self.read_inner()
            .map_err(|error| format!("read queue {}: {error}", self.path.display()))
    }

    fn read_inner(&self) -> io::Result<Observation> {
        #[cfg(any(test, feature = "test-support"))]
        runtime_store::durable_publish::flush_probe::snapshot_read(self.path)?;
        let meta = match fs::symlink_metadata(self.path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Observation { opened: None });
            }
            Err(error) => return Err(error),
        };
        if !meta.is_file() {
            return Err(io::Error::other("queue snapshot is not a regular file"));
        }
        let mut options = File::options();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let mut file = options.open(self.path)?;
        let identity = Identity::of(&meta);
        let opened = file.metadata()?;
        if !opened.is_file() || Identity::of(&opened) != identity {
            return Err(io::Error::other("queue snapshot changed during open"));
        }
        let mut bytes = String::new();
        file.read_to_string(&mut bytes)?;
        Ok(Observation {
            opened: Some((file, identity, bytes)),
        })
    }

    pub(in crate::services::turn_orchestrator) fn current(
        &self,
        observed: &Observation,
    ) -> Result<(), String> {
        let current = self.read()?;
        if current.identity() == observed.identity() && current.bytes() == observed.bytes() {
            Ok(())
        } else {
            Err("queue snapshot changed during durability confirmation".into())
        }
    }

    pub(in crate::services::turn_orchestrator) fn confirm(
        &self,
        observed: &Observation,
    ) -> Result<(), String> {
        if let Some((file, _, _)) = observed.opened.as_ref() {
            #[cfg(any(test, feature = "test-support"))]
            runtime_store::durable_publish::flush_probe::snapshot_sync(self.path)
                .map_err(|error| format!("queue snapshot file sync unavailable: {error}"))?;
            file.sync_all()
                .map_err(|error| format!("queue snapshot file sync unavailable: {error}"))?;
        }
        // To confirm absence, flush the directory containing the first missing component.
        let mut target = self.path;
        while let Some(parent) = target.parent() {
            match fs::symlink_metadata(parent) {
                Ok(meta) if meta.is_dir() || parent == self.root => break,
                Ok(_) => return Err("queue path parent is not a regular directory".into()),
                Err(error) if error.kind() == io::ErrorKind::NotFound && parent != self.root => {
                    target = parent
                }
                Err(error) => return Err(format!("queue parent unavailable: {error}")),
            }
        }
        confirm_flush(retry_published_status(
            target,
            AtomicWriteContext::new("queued_input_v2").durable_root(&self.root),
        ))?;
        self.current(observed)
    }
}

pub(super) fn confirm_flush(status: FlushStatus) -> Result<(), String> {
    match status {
        FlushStatus::Flushed => Ok(()),
        FlushStatus::UnflushedPlatform => Err("queue snapshot durability unsupported".into()),
        FlushStatus::SyncFailed { stage, error } => Err(format!(
            "queue snapshot directory sync unconfirmed ({stage:?}): {error}"
        )),
    }
}

pub(in crate::services::turn_orchestrator) fn confirmed_snapshot(
    path: &Path,
    namespace: &str,
) -> Result<Option<SnapshotRead>, String> {
    let file = lock(path, true)?;
    let observed = file.read()?;
    let snapshot = observed.bytes().map(inspect).transpose()?;
    if let Some(SnapshotRead::ReadOnlyV2(v2)) = &snapshot {
        v2.verify_namespace(namespace)?;
        file.confirm(&observed)?;
    } else if snapshot.is_none() && crate::domain::file_sync::PARENT_DIR_FSYNC_FLUSHES {
        file.confirm(&observed)?;
    }
    Ok(snapshot)
}
