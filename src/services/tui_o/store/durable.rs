use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;

use super::{StoreError, damage};
use crate::domain::atomic_write::UnpublishedTemp;
use crate::domain::file_sync::fsync_parent_dir;
use crate::services::platform::private_file::create_private;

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

fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{}{TMP_SUFFIX}", uuid::Uuid::new_v4().simple()));
    PathBuf::from(name)
}

fn write_synced(
    path: &Path,
    bytes: &[u8],
    create: impl FnOnce(&Path) -> io::Result<File>,
) -> io::Result<UnpublishedTemp> {
    let created = create(path)?;
    let temp = UnpublishedTemp::new(path);
    let mut file = created;
    #[cfg(any(test, feature = "test-support"))]
    fault::strike(path, fault::Step::Write)?;
    file.write_all(bytes)?;
    #[cfg(any(test, feature = "test-support"))]
    fault::note_sync(path);
    file.sync_all()?;
    Ok(temp)
}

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

pub(super) fn create_once(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = tmp_path(path);
    let temp = write_synced(&tmp, bytes, |tmp| File::create_new(tmp))?;
    fs::hard_link(&tmp, path)?;
    fsync_parent_dir(path)?;
    fs::remove_file(&tmp)?;
    temp.published();
    Ok(())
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

pub(super) fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    publish_with(path, bytes, |tmp| File::create_new(tmp))?;
    sync_replacement(path)
}

pub(crate) fn replace_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    publish_private(path, bytes)?;
    #[cfg(unix)]
    sync_replacement(path)?;
    Ok(())
}

pub(crate) fn publish_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    #[cfg(unix)]
    return publish_with(path, bytes, |tmp| create_private(tmp, false));
    #[cfg(windows)]
    {
        let tmp = tmp_path(path);
        let temp = write_synced(&tmp, bytes, |tmp| create_private(tmp, false))?;
        crate::services::platform::private_file::windows::rename_write_through(&tmp, path)?;
        temp.published();
        Ok(())
    }
}

fn publish_with(
    path: &Path,
    bytes: &[u8],
    create: impl FnOnce(&Path) -> io::Result<File>,
) -> io::Result<()> {
    let tmp = tmp_path(path);
    let temp = write_synced(&tmp, bytes, create)?;
    fs::rename(&tmp, path)?;
    temp.published();
    Ok(())
}

pub(crate) fn sync_replacement(path: &Path) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    {
        fault::strike(path, fault::Step::ReplaceDirSync)?;
        fault::note_sync(path);
    }
    fsync_parent_dir(path)
}

pub(super) fn append_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().append(true).open(path)?;
    append_file_synced(&mut file, path, bytes)
}

pub(crate) fn append_file_synced(file: &mut File, path: &Path, bytes: &[u8]) -> io::Result<()> {
    append_file(file, path, bytes)?;
    sync_file(file, path)
}

pub(crate) fn append_file(file: &mut File, _path: &Path, bytes: &[u8]) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some((kept, error)) = fault::append(_path, bytes) {
        file.write_all(kept)?;
        return Err(error);
    }
    file.write_all(bytes)
}

pub(crate) fn sync_file(file: &File, _path: &Path) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    fault::note_sync(_path);
    file.sync_data()
}

pub(super) fn truncate_synced(path: &Path, len: u64) -> io::Result<()> {
    let file = OpenOptions::new().write(true).open(path)?;
    file.set_len(len)?;
    file.sync_all()
}

pub(super) struct LockedFile(File);

impl LockedFile {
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

pub(super) fn read_limited(
    path: &Path,
    limit: u64,
    oversized: &str,
) -> Result<Option<Vec<u8>>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > limit {
        return Err(oversized.into());
    }
    Ok(Some(bytes))
}

pub(super) fn replace_checked(path: &Path, bytes: &[u8]) -> Result<Option<String>, String> {
    match replace(path, bytes) {
        Ok(()) => Ok(None),
        Err(error) if fs::read(path).is_ok_and(|now| now == bytes) => Ok(Some(error.to_string())),
        Err(error) => Err(error.to_string()),
    }
}

pub(super) fn known_fields(read: &serde_json::Value, model: &serde_json::Value) -> bool {
    use serde_json::Value::{Array, Object};
    match (read, model) {
        (Object(read), Object(model)) => read.iter().all(|(key, value)| {
            model
                .get(key)
                .is_some_and(|expected| known_fields(value, expected))
        }),
        (Array(read), Array(model)) => read.iter().zip(model).all(|(a, b)| known_fields(a, b)),
        _ => true,
    }
}

pub(super) fn replace_json(path: &Path, record: &impl serde::Serialize) -> Result<(), StoreError> {
    Ok(replace(path, &serde_json::to_vec(record)?)?)
}

pub(super) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, StoreError> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| damage(format!("{}: {error}", path.display()))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod fault {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, MutexGuard, PoisonError};

    use tokio::time::Instant;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Step {
        Append(Keep),
        Write,
        ReplaceDirSync,
        Cut,
        CutSync,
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
        left: Option<usize>,
    }

    #[derive(Default)]
    struct Registry {
        next: u64,
        plants: Vec<Plant>,
        watched: Vec<(u64, PathBuf, [Vec<Instant>; 2])>,
    }

    static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
        next: 0,
        plants: Vec::new(),
        watched: Vec::new(),
    });

    fn registry() -> MutexGuard<'static, Registry> {
        REGISTRY.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub struct Planted(u64);

    impl Drop for Planted {
        fn drop(&mut self) {
            registry().plants.retain(|plant| plant.id != self.0);
        }
    }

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

    pub fn append<'a>(path: &Path, bytes: &'a [u8]) -> Option<(&'a [u8], io::Error)> {
        let (step, error) = take(path, |step| matches!(step, Step::Append(_)))?;
        let kept = match step {
            Step::Append(Keep::Nothing) => &bytes[..0],
            Step::Append(Keep::Half) => &bytes[..bytes.len() / 2],
            _ => bytes,
        };
        Some((kept, error))
    }

    const OPENS: usize = 0;
    const SYNCS: usize = 1;

    pub struct Watch(u64);

    impl Drop for Watch {
        fn drop(&mut self) {
            registry().watched.retain(|(id, ..)| *id != self.0);
        }
    }

    impl Watch {
        pub fn opens(&self) -> Vec<Instant> {
            self.seen(OPENS)
        }

        pub fn syncs(&self) -> Vec<Instant> {
            self.seen(SYNCS)
        }

        fn seen(&self, kind: usize) -> Vec<Instant> {
            let registry = registry();
            let watched = registry.watched.iter().find(|(id, ..)| *id == self.0);
            watched
                .map(|(_, _, seen)| seen[kind].clone())
                .unwrap_or_default()
        }
    }

    pub fn watch(under: &Path) -> Watch {
        let mut registry = registry();
        registry.next += 1;
        let id = registry.next;
        registry
            .watched
            .push((id, under.to_path_buf(), Default::default()));
        Watch(id)
    }

    pub fn note_open(dir: &Path) {
        note(dir, OPENS);
    }

    pub(super) fn note_sync(path: &Path) {
        note(path, SYNCS);
    }

    fn note(path: &Path, kind: usize) {
        let now = Instant::now();
        let mut registry = registry();
        let watched = registry
            .watched
            .iter_mut()
            .filter(|(_, under, ..)| path.starts_with(under));
        watched.for_each(|(_, _, seen)| seen[kind].push(now));
    }
}
