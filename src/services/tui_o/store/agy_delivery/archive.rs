use super::*;
use std::collections::{BTreeMap, HashSet};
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

pub(in crate::services::tui_o::store) fn has_archive(
    root: &Path,
    channel: u64,
) -> Result<bool, StoreError> {
    for provider in PROVIDERS {
        if let Some(dir) = scoped(root, channel, provider, false)?
            && done(&dir, false)?.is_some()
        {
            return Ok(true);
        }
    }
    Ok(false)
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
    return fs::rename(src, dst);
    #[cfg(windows)]
    windows::rename_write_through(src, dst)
}

fn sync_moves(archive: &Path, dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    for dir in [archive, dir] {
        fsync_parent_dir(&dir.join(DONE))?;
    }
    #[cfg(windows)]
    let _ = (archive, dir);
    Ok(())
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

fn proofs(state: &State) -> impl Iterator<Item = String> {
    let turn = state
        .live
        .as_ref()
        .filter(|_| !state.autonomous())
        .map(|live| {
            let kind = if state.last_seq == 0 {
                "empty"
            } else {
                "worked"
            };
            format!("{}.{kind}", live.execution_nonce)
        });
    let cleared = state
        .cleared()
        .then(|| format!("{}.cleared", state.key.nonce));
    turn.into_iter().chain(cleared)
}

fn mark(archive: &Path, proofs: BTreeMap<String, SystemTime>) -> Result<(), StoreError> {
    if proofs.is_empty() {
        return Ok(());
    }
    let _lock = proof_lock(archive)?;
    for (name, modified) in proofs {
        let path = archive.join(name);
        match fs::symlink_metadata(&path) {
            Ok(meta) if !meta.is_file() => return Err(damage("invalid delivery proof")),
            Ok(meta) if meta.modified()? >= modified => continue,
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
            _ => (),
        }
        let temp = archive.join(format!("{}.tmp", Uuid::new_v4().simple()));
        let file = crate::services::platform::private_file::create_private(&temp, false)?;
        let guard = crate::domain::atomic_write::UnpublishedTemp::new(&temp);
        file.set_modified(modified)?;
        drop(file);
        move_file(&temp, &path)?;
        guard.published();
    }
    #[cfg(unix)]
    fsync_parent_dir(&archive.join(DONE))?;
    Ok(())
}

fn relocate(dir: &Path, archive: &Path, id: NonZeroU64) -> Result<Option<PathBuf>, StoreError> {
    let path = dir.join(format!("{id}.json"));
    let dst = archive.join(format!("{id}.json"));
    if dst.try_exists()? {
        forget_unsent(dir, id)?;
        if dst.try_exists()? {
            tracing::warn!(path = %path.display(), "archived journal identity collision; record stays open");
            return Ok(None);
        }
    }
    let display = path.with_extension("display");
    match fs::symlink_metadata(&display) {
        Ok(meta) if meta.is_file() => move_file(&display, &dst.with_extension("display"))?,
        Ok(_) => return Err(damage("invalid recorded display")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    move_file(&path, &dst)?;
    Ok(Some(dst))
}

pub(super) fn publish(path: &mut PathBuf, state: &State) -> Result<(), StoreError> {
    let dir = path
        .parent()
        .ok_or_else(|| damage("missing journal directory"))?;
    if dir.file_name().is_some_and(|name| name == DONE) || !plan::Plan::delivered(state) {
        return Ok(());
    }
    let archive = done(dir, true)?.ok_or_else(|| damage("missing delivery archive"))?;
    let modified = fs::symlink_metadata(&*path)?.modified()?;
    mark(
        &archive,
        proofs(state).map(|name| (name, modified)).collect(),
    )?;
    if let Some(dst) = relocate(dir, &archive, state.key.id)? {
        sync_moves(&archive, dir)?;
        *path = dst;
    }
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

fn new_history(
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

pub fn with_history(
    mut open: Vec<State>,
    root: &Path,
    channel: u64,
    seen: &mut HashSet<PathBuf>,
) -> Result<Vec<State>, StoreError> {
    open.extend(new_history(root, channel, seen)?);
    Ok(open)
}

pub fn migrate_completed(root: &Path, channel: u64) -> Result<(), StoreError> {
    for provider in PROVIDERS {
        let Some(dir) = scoped(root, channel, provider, false)? else {
            continue;
        };
        let finished = |state: &State| !state.cleared() && plan::Plan::delivered(state);
        let mut states = read_dir_states(&dir, channel)?;
        states.retain(finished);
        if states.is_empty() {
            continue;
        }
        let archive = done(&dir, true)?.ok_or_else(|| damage("missing delivery archive"))?;
        let mut marks = BTreeMap::new();
        for state in &states {
            let modified = match fs::symlink_metadata(dir.join(format!("{}.json", state.key.id))) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                meta => meta?.modified()?,
            };
            for name in proofs(state) {
                let latest = marks.entry(name).or_insert(modified);
                *latest = modified.max(*latest);
            }
        }
        mark(&archive, marks)?;
        for s in states {
            let (path, _lock, current) = match Journal::locked(&dir, s.key) {
                Err(error) if error.would_block() => continue,
                result => result?,
            };
            if path.parent() == Some(dir.as_path())
                && current.is_some_and(|now| now.lease() == s.lease() && finished(&now))
            {
                relocate(&dir, &archive, s.key.id)?;
            }
        }
        sync_moves(&archive, &dir)?;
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

fn transcript_open(profile: Option<&Path>, state: &State) -> bool {
    use crate::services::agy_acp::{relay::launch::Screen, session_files::Folder};
    let typed = |live: &Live| !live.screen_inputs.is_empty();
    let (Some(profile), true) = (profile, state.live.as_ref().is_some_and(typed)) else {
        return false;
    };
    let Some(Terminal::Done { conversation, .. }) = state.recorded.as_ref().map(|r| &r.terminal)
    else {
        return false;
    };
    Screen::transcript(
        &profile.join(Folder::Shared.name()),
        &conversation.to_string(),
    )
    .is_some_and(|path| path.try_exists().unwrap_or(true))
}

fn remove_idle(
    dir: &Path,
    channel: NonZeroU64,
    id: NonZeroU64,
    path: &Path,
    idle: impl Fn() -> io::Result<bool>,
) -> Result<bool, StoreError> {
    if !idle()? {
        return Ok(false);
    }
    let key = TurnKey {
        destination: channel,
        id,
        nonce: Uuid::nil(),
    };
    let lock = match Journal::lock(dir, key) {
        Err(error) if error.would_block() => return Ok(false),
        result => result?,
    };
    if !idle()? {
        return Ok(false);
    }
    if path.extension().is_some_and(|kind| kind == "lock") {
        let _held = cfg!(unix).then_some(lock);
        durable::unlink_synced(path, false)?;
        return Ok(true);
    }
    durable::unlink_synced(path, false)?;
    durable::unlink_synced(&path.with_extension("display"), true)?;
    Ok(true)
}

fn purge_archive(
    root: &Path,
    channel: NonZeroU64,
    (dir, archive): (&Path, &Path),
    profile: Option<&Path>,
    cutoff: SystemTime,
) -> Result<usize, StoreError> {
    let list = |dir: &Path| {
        let entries = fs::read_dir(dir)?;
        entries
            .map(|e| Ok(e?.path()))
            .collect::<io::Result<Vec<_>>>()
    };
    let file = |path: &Path| {
        fs::symlink_metadata(path)
            .ok()
            .filter(fs::Metadata::is_file)
    };
    let stale = |path: &Path| {
        file(path).is_some_and(|meta| meta.modified().is_ok_and(|modified| modified < cutoff))
    };
    let kept = |path: &Path, error: StoreError| {
        tracing::warn!(path = %path.display(), ?error, "delivery archive record kept");
    };
    let orphan = |id: NonZeroU64| -> io::Result<bool> {
        let name = format!("{id}.json");
        Ok(!archive.join(&name).try_exists()? && !dir.join(&name).try_exists()?)
    };
    let files = list(archive)?;
    let mut records = Vec::new();
    for path in files.iter().filter(|path| file(path).is_some()) {
        let Some(id) = journal_id(path) else { continue };
        match read_state(path) {
            Ok(Some(state))
                if READABLE_VERSIONS.contains(&state.version)
                    && state.valid_live()
                    && plan::Plan::delivered(&state)
                    && state.key.id == id
                    && state.key.destination == channel =>
            {
                records.push((path, state));
            }
            Ok(None) => {}
            Ok(Some(_)) => kept(path, damage("invalid archived delivery")),
            Err(error) => kept(path, error),
        }
    }
    let execution = |state: &State| state.live.as_ref().map(|live| live.execution_nonce);
    let screens: HashSet<_> = records
        .iter()
        .filter(|(_, state)| transcript_open(profile, state))
        .filter_map(|(_, state)| execution(state))
        .collect();
    let replayable = |id: Uuid| {
        let relay = root.join("ar").join(id.simple().to_string());
        screens.contains(&id) || relay.try_exists().unwrap_or(true)
    };
    let mut removed = 0;
    for (path, state) in &records {
        if stale(path) && !execution(state).is_some_and(replayable) {
            match remove_idle(dir, channel, state.key.id, path, || Ok(stale(path))) {
                Ok(done) => removed += usize::from(done),
                Err(error) => kept(path, error),
            }
        }
    }
    let nonces: HashSet<_> = records
        .iter()
        .filter(|(path, _)| path.try_exists().unwrap_or(true))
        .map(|(_, state)| state.key.nonce)
        .collect();
    for path in files.iter().chain(&list(dir)?) {
        let kind = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let result = match kind {
            "display" | "lock" => {
                let Some(id) = journal_id(&path.with_extension("json")) else {
                    continue;
                };
                remove_idle(dir, channel, id, path, || Ok(stale(path) && orphan(id)?)).map(drop)
            }
            "worked" | "empty" | "cleared" if stale(path) => {
                let stem = path.file_stem().and_then(|s| s.to_str());
                let Some(id) = stem.and_then(|s| Uuid::parse_str(s).ok()) else {
                    continue;
                };
                if nonces.contains(&id) || kind != "cleared" && replayable(id) {
                    continue;
                }
                proof_lock(archive).and_then(|_lock| {
                    if stale(path) {
                        durable::unlink_synced(path, true)?;
                    }
                    Ok(())
                })
            }
            _ => continue,
        };
        if let Err(error) = result {
            kept(path, error);
        }
    }
    Ok(removed)
}

pub fn purge_done(root: &Path, now: SystemTime) -> Result<usize, StoreError> {
    let Some(cutoff) = now.checked_sub(Duration::from_secs(30 * 86400)) else {
        return Ok(0);
    };
    let base = root.join(super::super::STORE_DIR_NAME);
    if !directory_exists(root, false)? || !directory_exists(&base, false)? {
        return Ok(0);
    }
    let profile = crate::services::agy_acp::session_files::agy_profile();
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
            let purged = scoped(root, channel.get(), provider, false).and_then(|dir| {
                let Some(dir) = dir else { return Ok(0) };
                let Some(archive) = done(&dir, false)? else {
                    return Ok(0);
                };
                purge_archive(root, channel, (&dir, &archive), profile.as_deref(), cutoff)
            });
            match purged {
                Ok(count) => removed += count,
                Err(error) => {
                    tracing::warn!(channel, provider, ?error, "delivery archive retention held");
                }
            }
        }
    }
    Ok(removed)
}
