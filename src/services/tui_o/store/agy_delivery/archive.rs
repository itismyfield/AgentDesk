use super::*;
use std::collections::HashSet;
use std::time::{Duration, SystemTime};

const DONE: &str = "done";

fn done(dir: &Path, create: bool) -> Result<Option<PathBuf>, StoreError> {
    let path = dir.join(DONE);
    if create && !directory_exists(&path, true)? {
        #[cfg(unix)]
        durable::ensure_dir(&path)?;
        #[cfg(windows)]
        if let Err(error) = windows::create_directory(&path)
            && error.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(error.into());
        }
    }
    Ok(directory_exists(&path, true)?.then_some(path))
}

pub(super) fn lookup(dir: &Path, id: NonZeroU64) -> Result<(PathBuf, Option<State>), StoreError> {
    let name = format!("{id}.json");
    let path = dir.join(&name);
    let active = read_state(&path)?;
    if active.is_none()
        && let Some(archive) = done(dir, false)?
    {
        let path = archive.join(name);
        if let Some(state) = read_state(&path)? {
            if !state.is_terminal() {
                return Err(damage("unsettled journal in delivery archive"));
            }
            return Ok((path, Some(state)));
        }
    }
    Ok((path, active))
}

pub fn known_inputs(root: &Path, channel: u64, id: NonZeroU64) -> Result<Vec<State>, StoreError> {
    let mut found = Vec::new();
    for provider in PROVIDERS {
        if let Some(dir) = scoped(root, channel, provider, false)?
            && let Some(state) = lookup(&dir, id)?.1
        {
            if state.key.destination.get() != channel
                || state.key.id != id
                || state.key.nonce.is_nil()
                || !READABLE_VERSIONS.contains(&state.version)
                || !state.valid_live()
            {
                return Err(damage("invalid recorded input identity"));
            }
            found.push(state);
        }
    }
    Ok(found)
}

pub(super) fn read_display(path: &Path) -> Result<Option<(Hash, Hash, String)>, StoreError> {
    let side = path.with_extension("display");
    let value = read_record(&side)?;
    if value.is_none()
        && let Some(dir) = path.parent()
        && dir.file_name().is_some_and(|name| name != DONE)
        && let Some(archive) = done(dir, false)?
        && let Some(name) = side.file_name()
    {
        return read_record(&archive.join(name));
    }
    Ok(value)
}

fn move_file(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        fs::rename(src, dst)?;
        fsync_parent_dir(dst)?;
        fsync_parent_dir(src)
    }
    #[cfg(windows)]
    windows::rename_write_through(src, dst)
}

pub(super) fn forget_unsent(dir: &Path, id: NonZeroU64) -> Result<(), StoreError> {
    if let Some(archive) = done(dir, false)? {
        let old = archive.join(format!("{id}.json"));
        if read_state(&old)?.is_some_and(|s| s.unsent_failure()) {
            durable::unlink_synced(&old, false)?;
            durable::unlink_synced(&old.with_extension("display"), true)?;
        }
    }
    Ok(())
}

fn proof_lock(dir: &Path) -> Result<durable::LockedFile, StoreError> {
    Ok(durable::LockedFile::lock(Journal::lock_file(
        dir.join("proof.lock"),
    )?)?)
}

fn mark(dir: &Path, name: String, modified: SystemTime) -> Result<(), StoreError> {
    let _lock = proof_lock(dir)?;
    let path = dir.join(name);
    match fs::symlink_metadata(&path) {
        Ok(meta) if !meta.is_file() => return Err(damage("invalid delivery proof")),
        Ok(meta) if meta.modified()? >= modified => return Ok(()),
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
        _ => (),
    }
    let temp = dir.join(format!("{}.tmp", Uuid::new_v4().simple()));
    let file = crate::services::platform::private_file::create_private(&temp, false)?;
    let guard = crate::domain::atomic_write::UnpublishedTemp::new(&temp);
    file.set_modified(modified)?;
    file.sync_all()?;
    drop(file);
    move_file(&temp, &path)?;
    guard.published();
    Ok(())
}

pub(super) fn publish(path: &mut PathBuf, state: &State) -> Result<(), StoreError> {
    let dir = path
        .parent()
        .ok_or_else(|| damage("missing journal directory"))?;
    if dir.file_name().is_some_and(|name| name == DONE) || !plan::Plan::delivered(state) {
        return Ok(());
    }
    let archive = done(dir, true)?.ok_or_else(|| damage("missing delivery archive"))?;
    let dst = archive.join(format!("{}.json", state.key.id));
    if dst.try_exists()? {
        forget_unsent(dir, state.key.id)?;
        if dst.try_exists()? {
            return Err(damage("archived journal identity collision"));
        }
    }
    let modified = fs::symlink_metadata(&*path)?.modified()?;
    if let Some(live) = &state.live
        && !state.autonomous()
    {
        let kind = if state.last_seq == 0 {
            "empty"
        } else {
            "worked"
        };
        mark(
            &archive,
            format!("{}.{kind}", live.execution_nonce),
            modified,
        )?;
    }
    if state.cleared() {
        mark(&archive, format!("{}.cleared", state.key.nonce), modified)?;
    }
    let display = path.with_extension("display");
    match fs::symlink_metadata(&display) {
        Ok(meta) if meta.is_file() => move_file(&display, &dst.with_extension("display"))?,
        Ok(_) => return Err(damage("invalid recorded display")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    move_file(path, &dst)?;
    *path = dst;
    Ok(())
}

fn proof(root: &Path, channel: u64, name: &str) -> Result<bool, StoreError> {
    for provider in PROVIDERS {
        if let Some(dir) = scoped(root, channel, provider, false)?
            && let Some(archive) = done(&dir, false)?
        {
            match fs::symlink_metadata(archive.join(name)) {
                Ok(meta) if meta.is_file() && meta.len() == 0 => return Ok(true),
                Ok(_) => return Err(damage("invalid archived delivery proof")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(false)
}

pub fn archived_for_execution(
    root: &Path,
    channel: u64,
    execution: Uuid,
) -> Result<Option<bool>, StoreError> {
    if proof(root, channel, &format!("{execution}.worked"))? {
        return Ok(Some(true));
    }
    Ok(proof(root, channel, &format!("{execution}.empty"))?.then_some(false))
}

pub fn archived_clear(root: &Path, key: TurnKey) -> Result<bool, StoreError> {
    proof(
        root,
        key.destination.get(),
        &format!("{}.cleared", key.nonce),
    )
}

pub fn new_history(
    root: &Path,
    channel: u64,
    seen: &mut HashSet<PathBuf>,
) -> Result<Vec<State>, StoreError> {
    let mut states = Vec::new();
    for provider in PROVIDERS {
        if let Some(dir) = scoped(root, channel, provider, false)?
            && let Some(archive) = done(&dir, false)?
        {
            let records = read_matching(&archive, channel, |path| !seen.contains(path))?;
            for state in &records {
                if !state.is_terminal() {
                    return Err(damage("unsettled archived delivery"));
                }
                if !state.unsent_failure() {
                    seen.insert(archive.join(format!("{}.json", state.key.id)));
                }
            }
            states.extend(records);
        }
    }
    Ok(states)
}

pub fn migrate_completed(root: &Path, channel: u64) -> Result<(), StoreError> {
    for provider in PROVIDERS {
        let Some(dir) = scoped(root, channel, provider, false)? else {
            continue;
        };
        for s in read_dir_states(&dir, channel)?
            .into_iter()
            .filter(|s| s.is_terminal() && !s.cleared())
        {
            let (mut path, _lock, state) = match Journal::locked(&dir, s.key) {
                Err(error) if error.would_block() => continue,
                result => result?,
            };
            if let Some(current) = state
                && current.lease() == s.lease()
                && !current.cleared()
            {
                publish(&mut path, &current)?;
            }
        }
    }
    Ok(())
}

pub fn finish_clear(
    root: &Path,
    provider: &str,
    lease: TurnLease,
    execution: Uuid,
) -> Result<(), StoreError> {
    let Some(dir) = scoped(root, lease.key.destination.get(), provider, false)? else {
        return Ok(());
    };
    let (mut path, _lock, state) = Journal::locked(&dir, lease.key)?;
    if let Some(state) = state
        && state.lease() == lease
        && state.cleared()
        && state
            .live
            .as_ref()
            .is_some_and(|live| live.execution_nonce == execution)
    {
        publish(&mut path, &state)?;
    }
    Ok(())
}

fn journal_id(path: &Path) -> Option<NonZeroU64> {
    if path.extension()? != "json" {
        return None;
    }
    let stem = path.file_stem()?.to_str()?;
    let id = stem.parse::<NonZeroU64>().ok()?;
    (id.to_string() == stem).then_some(id)
}

pub fn purge_done(root: &Path, now: SystemTime) -> Result<usize, StoreError> {
    let Some(cutoff) = now.checked_sub(Duration::from_secs(30 * 86400)) else {
        return Ok(0);
    };
    let base = root.join(super::super::STORE_DIR_NAME);
    if !directory_exists(root, false)? || !directory_exists(&base, false)? {
        return Ok(0);
    }
    let mut removed = 0;
    for entry in fs::read_dir(&base)? {
        let entry = entry?;
        let Some(channel) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<NonZeroU64>().ok())
        else {
            continue;
        };
        if !entry.file_type()?.is_dir() || entry.file_name() != channel.to_string().as_str() {
            continue;
        }
        for provider in PROVIDERS {
            let Some(dir) = scoped(root, channel.get(), provider, false)? else {
                continue;
            };
            let Some(archive) = done(&dir, false)? else {
                continue;
            };
            for entry in fs::read_dir(&archive)? {
                let entry = entry?;
                let path = entry.path();
                let stale = || {
                    fs::symlink_metadata(&path)
                        .is_ok_and(|m| m.is_file() && m.modified().is_ok_and(|at| at < cutoff))
                };
                if !stale() {
                    continue;
                }
                if let Some(id) = journal_id(&path) {
                    let key = TurnKey {
                        destination: channel,
                        id,
                        nonce: Uuid::nil(),
                    };
                    let _lock = match Journal::lock(&dir, key) {
                        Err(e) if e.would_block() => continue,
                        result => result?,
                    };
                    if stale()
                        && let Some(state) = read_state(&path)?
                        && READABLE_VERSIONS.contains(&state.version)
                        && state.valid_live()
                        && plan::Plan::delivered(&state)
                        && state.key.id == id
                        && state.key.destination == channel
                    {
                        durable::unlink_synced(&path, false)?;
                        durable::unlink_synced(&path.with_extension("display"), true)?;
                        removed += 1;
                    }
                } else if matches!(
                    path.extension().and_then(|s| s.to_str()),
                    Some("worked" | "empty" | "cleared")
                ) && path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|id| Uuid::parse_str(id).is_ok())
                {
                    let _lock = proof_lock(&archive)?;
                    if stale() {
                        durable::unlink_synced(&path, true)?;
                    }
                } else if path.extension().and_then(|s| s.to_str()) == Some("display")
                    && let Some(id) = journal_id(&path.with_extension("json"))
                {
                    let key = TurnKey {
                        destination: channel,
                        id,
                        nonce: Uuid::nil(),
                    };
                    let _lock = match Journal::lock(&dir, key) {
                        Err(e) if e.would_block() => continue,
                        result => result?,
                    };
                    if !path.with_extension("json").try_exists()?
                        && !dir.join(format!("{id}.json")).try_exists()?
                        && stale()
                    {
                        durable::unlink_synced(&path, true)?;
                    }
                }
            }
        }
    }
    Ok(removed)
}
