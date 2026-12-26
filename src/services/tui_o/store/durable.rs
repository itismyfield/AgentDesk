//! Crash-ordered file primitives: create-once, atomic replace, synced append and tail truncation.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;

use super::{StoreError, damage};
use crate::domain::file_sync::fsync_parent_dir;
use crate::services::platform::private_file::create_private;

/// Creates `dir` if absent (a symlink is refused) and flushes its entry in the parent.
pub(super) fn ensure_dir(dir: &Path) -> io::Result<()> {
    if let Err(error) = fs::create_dir(dir) {
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(error);
        }
    }
    if !fs::symlink_metadata(dir)?.is_dir() {
        return Err(io::Error::other(format!(
            "{} is not a directory",
            dir.display()
        )));
    }
    fsync_parent_dir(dir)
}

const TMP_SUFFIX: &str = ".tmp";

/// A fresh temp name per write, so a retry never reuses an alias a crash left behind.
fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{}{TMP_SUFFIX}", uuid::Uuid::new_v4().simple()));
    PathBuf::from(name)
}

/// `create_new` never opens, and so never truncates, an inode that is already published.
fn write_synced(
    path: &Path,
    bytes: &[u8],
    create: impl FnOnce(&Path) -> io::Result<File>,
) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    fault::strike(path, fault::Step::Write)?;
    let mut file = create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Unlinks temp files a crash left in `dir`, including hard-link aliases of published files.
pub(super) fn sweep_tmp(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let name = path.file_name().and_then(|name| name.to_str());
        if name.is_some_and(|name| name.ends_with(TMP_SUFFIX)) && path.is_file() {
            unlink_synced(&path, true)?;
        }
    }
    Ok(())
}

pub(crate) fn unlink_synced(path: &Path, allow_missing: bool) -> io::Result<()> {
    if let Err(error) = fs::remove_file(path)
        && !(allow_missing && error.kind() == io::ErrorKind::NotFound)
    {
        return Err(error);
    }
    fsync_parent_dir(path)
}

/// Publishes `bytes` at `path` once; the link fails if it exists, and a crash leaves it absent or whole.
pub(super) fn create_once(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = tmp_path(path);
    let published = write_synced(&tmp, bytes, |tmp| File::create_new(tmp))
        .and_then(|()| fs::hard_link(&tmp, path))
        .and_then(|()| fsync_parent_dir(path));
    let removed = fs::remove_file(&tmp);
    published.and(removed)
}

pub(super) fn ensure_schema_one_floor(root: &Path, name: &str, label: &str) -> io::Result<()> {
    const CONTENT: &[u8] = b"1\n";
    let path = &root.join(name);
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if let Err(error) = create_once(path, CONTENT)
                && error.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(error);
            }
        }
        Err(error) => return Err(error),
        Ok(_) => {}
    }
    if !fs::symlink_metadata(path)?.is_file() || fs::read(path)? != CONTENT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{label} is not a regular schema-1 marker"),
        ));
    }
    File::open(root.join(name))?.sync_all()?;
    fsync_parent_dir(path)
}

/// Replaces `path` atomically: temp write, fsync, rename, then the directory entry.
pub(super) fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_with(path, bytes, |tmp| File::create_new(tmp))
}

pub(super) fn replace_in_dir(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("no directory"))?;
    ensure_dir(dir)?;
    sweep_tmp(dir)?;
    replace(path, bytes)
}

pub(crate) fn replace_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_with(path, bytes, |tmp| create_private(tmp, false))
}

fn replace_with(
    path: &Path,
    bytes: &[u8],
    create: impl FnOnce(&Path) -> io::Result<File>,
) -> io::Result<()> {
    let tmp = tmp_path(path);
    write_synced(&tmp, bytes, create)?;
    fs::rename(&tmp, path)?;
    #[cfg(any(test, feature = "test-support"))]
    fault::strike(path, fault::Step::ReplaceDirSync)?;
    fsync_parent_dir(path)
}

pub(super) fn append_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().append(true).open(path)?;
    append_file_synced(&mut file, path, bytes)
}

pub(crate) fn append_file_synced(file: &mut File, _path: &Path, bytes: &[u8]) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some((kept, error)) = fault::append(_path, bytes) {
        file.write_all(kept)?;
        return Err(error);
    }
    file.write_all(bytes)?;
    file.sync_data()
}

/// Cuts an unfinished append off the end; only bytes no durable step relied on are removed.
pub(super) fn truncate_synced(path: &Path, len: u64) -> io::Result<()> {
    let file = OpenOptions::new().write(true).open(path)?;
    file.set_len(len)?;
    file.sync_all()
}

/// A file under its exclusive lock, released explicitly on drop: a child forked on another thread
/// shares the open file until its exec, and a lock left to the last close would outlive this handle.
pub(super) struct LockedFile(File);

impl LockedFile {
    /// Locks `file` without waiting; a lock held elsewhere is `WouldBlock`.
    pub(super) fn try_lock(file: File) -> io::Result<Self> {
        file.try_lock().map_err(io::Error::from)?;
        Ok(Self(file))
    }

    pub(super) fn lock(file: File) -> io::Result<Self> {
        file.lock()?;
        Ok(Self(file))
    }

    pub(super) fn try_shared(file: File) -> io::Result<Self> {
        file.try_lock_shared().map_err(io::Error::from)?;
        Ok(Self(file))
    }
}

impl Deref for LockedFile {
    type Target = File;

    fn deref(&self) -> &File {
        &self.0
    }
}

impl DerefMut for LockedFile {
    fn deref_mut(&mut self) -> &mut File {
        &mut self.0
    }
}

impl Drop for LockedFile {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub(super) fn replace_json(path: &Path, record: &impl serde::Serialize) -> Result<(), StoreError> {
    Ok(replace(path, &serde_json::to_vec(record)?)?)
}

/// Reads a JSON file; absent is `None`, unparsable is store damage.
pub(super) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, StoreError> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| damage(format!("{}: {error}", path.display()))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Test builds: store writes under a directory fail as a full disk would, and recovery attempts
/// and ledger withdrawals under it are recorded.
#[cfg(any(test, feature = "test-support"))]
pub mod fault {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, MutexGuard, PoisonError};

    use tokio::time::Instant;

    /// The store step a planted failure strikes.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Step {
        /// A synced append that first writes none, half or all of its bytes.
        Append(Keep),
        /// A temp file written for a create or a replace.
        Write,
        /// The directory sync of a replace, after its rename already published the new file.
        ReplaceDirSync,
        /// Cutting a withdrawn ledger line, before the cut or before its sync.
        Cut,
        CutSync,
        /// Recovering the channel's spool and cursors.
        SpoolRecovery,
        RefreshBeforeIntent,
        RefreshInstall,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Keep {
        Nothing,
        Half,
        All,
    }

    struct Plant {
        id: u64,
        under: PathBuf,
        step: Step,
        kind: io::ErrorKind,
        /// Strikes left; `None` strikes until the plant is dropped.
        left: Option<usize>,
    }

    #[derive(Default)]
    struct Registry {
        next: u64,
        plants: Vec<Plant>,
        watched: Vec<(u64, PathBuf, Vec<Instant>, usize)>,
    }

    static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
        next: 0,
        plants: Vec::new(),
        watched: Vec::new(),
    });

    fn registry() -> MutexGuard<'static, Registry> {
        REGISTRY.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Removes its plant when dropped: the space came back.
    pub struct Planted(u64);

    impl Drop for Planted {
        fn drop(&mut self) {
            registry().plants.retain(|plant| plant.id != self.0);
        }
    }

    /// Fails `step` under `under` with `kind` until dropped, or only `times` times.
    pub fn plant(under: &Path, step: Step, kind: io::ErrorKind, times: Option<usize>) -> Planted {
        let mut registry = registry();
        registry.next += 1;
        let id = registry.next;
        let (under, left) = (under.to_path_buf(), times);
        registry.plants.push(Plant {
            id,
            under,
            step,
            kind,
            left,
        });
        Planted(id)
    }

    fn take(path: &Path, wanted: impl Fn(Step) -> bool) -> Option<(Step, io::Error)> {
        let mut registry = registry();
        let plant = registry.plants.iter_mut().find(|plant| {
            path.starts_with(&plant.under) && wanted(plant.step) && plant.left != Some(0)
        })?;
        if let Some(left) = plant.left.as_mut() {
            *left -= 1;
        }
        Some((plant.step, io::Error::from(plant.kind)))
    }

    pub fn strike(path: &Path, step: Step) -> io::Result<()> {
        take(path, |planted| planted == step).map_or(Ok(()), |(_, error)| Err(error))
    }

    /// The bytes a planted append writes before it fails, and the failure.
    pub fn append<'a>(path: &Path, bytes: &'a [u8]) -> Option<(&'a [u8], io::Error)> {
        let (step, error) = take(path, |step| matches!(step, Step::Append(_)))?;
        let kept = match step {
            Step::Append(Keep::Nothing) => &bytes[..0],
            Step::Append(Keep::Half) => &bytes[..bytes.len() / 2],
            _ => bytes,
        };
        Some((kept, error))
    }

    /// Records recovery attempts and withdrawals under `under` until dropped.
    pub struct Watch(u64);

    impl Drop for Watch {
        fn drop(&mut self) {
            registry().watched.retain(|(id, ..)| *id != self.0);
        }
    }

    impl Watch {
        pub fn opens(&self) -> Vec<Instant> {
            let registry = registry();
            let watched = registry.watched.iter().find(|(id, ..)| *id == self.0);
            watched
                .map(|(_, _, opens, _)| opens.clone())
                .unwrap_or_default()
        }

        pub fn withdrawals(&self) -> usize {
            let registry = registry();
            let watched = registry.watched.iter().find(|(id, ..)| *id == self.0);
            watched.map_or(0, |(.., withdrawn)| *withdrawn)
        }
    }

    pub fn watch(under: &Path) -> Watch {
        let mut registry = registry();
        registry.next += 1;
        let id = registry.next;
        registry
            .watched
            .push((id, under.to_path_buf(), Vec::new(), 0));
        Watch(id)
    }

    pub fn note_open(dir: &Path) {
        let now = Instant::now();
        let mut registry = registry();
        let watched = registry
            .watched
            .iter_mut()
            .filter(|(_, under, ..)| dir.starts_with(under));
        watched.for_each(|(_, _, opens, _)| opens.push(now));
    }

    pub fn note_withdrawn(path: &Path) {
        let mut registry = registry();
        let watched = registry
            .watched
            .iter_mut()
            .filter(|(_, under, ..)| path.starts_with(under));
        watched.for_each(|(.., withdrawn)| *withdrawn += 1);
    }
}
