use crate::services::tui_o::shadow::capture::{Fingerprint, stat};
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

struct Cached {
    stamp: Option<Fingerprint>,
    read: Arc<dyn Any + Send + Sync>,
}

type Reads = HashMap<PathBuf, HashMap<TypeId, Cached>>;
static READS: LazyLock<Mutex<Reads>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn reads() -> MutexGuard<'static, Reads> {
    READS.lock().unwrap_or_else(|poison| poison.into_inner())
}

pub(super) fn stamp(path: &Path) -> io::Result<Option<Fingerprint>> {
    match stat::path(path) {
        Ok(meta) => Fingerprint::of(&meta).map(Some),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

// Callers hold LOGS; this cache never acquires it. Parser types keep their own validity rules.
pub(super) fn read<T: Send + Sync + 'static>(
    path: &Path,
    load: impl FnOnce(&Path) -> io::Result<T>,
) -> io::Result<Arc<T>> {
    let before = stamp(path)?;
    let kind = TypeId::of::<T>();
    if let Some(read) = reads()
        .get(path)
        .and_then(|parsed| parsed.get(&kind))
        .filter(|cached| cached.stamp == before)
        .and_then(|cached| Arc::clone(&cached.read).downcast::<T>().ok())
    {
        return Ok(read);
    }
    let read = Arc::new(load(path)?);
    if stamp(path)? == before {
        reads().entry(path.to_path_buf()).or_default().insert(
            kind,
            Cached {
                stamp: before,
                read: read.clone(),
            },
        );
    }
    Ok(read)
}

// Truncate/append/rollback may restore both length and a coarse timestamp, so invalidate first.
pub(super) fn invalidate(path: &Path) {
    reads().remove(path);
}

pub(super) fn read_by_content<T: Send + Sync + Clone + 'static>(
    path: &Path,
    parse: impl FnOnce(&[u8]) -> T,
) -> io::Result<T> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    let strict = crate::utils::parsed_bytes::reuse(path, bytes, |bytes| Ok(parse(bytes)));
    Ok(strict.map_err(io::Error::other)?.as_ref().clone())
}
