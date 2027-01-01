use adk_runtime::services::agy_acp::relay;
use std::collections::{BTreeMap, HashSet};
#[cfg(unix)]
use std::ffi::CString;
use std::ffi::OsStr;
#[cfg(unix)]
use std::fs::OpenOptions;
use std::fs::{self, File, Metadata};
use std::io::{self, BufRead, BufReader, Read};
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd};
#[cfg(unix)]
use std::os::unix::{
    ffi::OsStrExt,
    fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};
use uuid::Uuid;

const MAX_AGE: Duration = Duration::from_secs(30 * 86_400);
const MAX_RECORD: u64 = 1024 * 1024;
const MAX_ENTRIES: usize = 32_768;
const MAX_DEPTH: usize = 32;

#[derive(Default)]
pub(super) struct TranscriptCleanupReport {
    pub(super) codex_deleted_files: usize,
    pub(super) codex_freed_bytes: u64,
    pub(super) agy_deleted_dirs: usize,
    pub(super) agy_freed_bytes: u64,
}

#[derive(Clone, Default)]
pub(super) struct TranscriptProtection {
    pub(super) paths: HashSet<PathBuf>,
    pub(super) ids: HashSet<Uuid>,
    pub(super) busy: HashSet<u64>,
}

fn invalid() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidData)
}

fn read_optional(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        #[cfg(windows)]
        Ok(meta)
            if std::os::windows::fs::MetadataExt::file_attributes(&meta)
                & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
                != 0 =>
        {
            Err(invalid())
        }
        Ok(meta) if meta.file_type().is_symlink() => Err(invalid()),
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn protected_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "auth.json"
            | "config.toml"
            | "history.jsonl"
            | "settings.json"
            | "gemini.md"
            | "mcp"
            | "skills"
    ) || lower.starts_with("credentials")
}

fn old(meta: &Metadata, now: SystemTime) -> io::Result<bool> {
    Ok(now
        .duration_since(meta.modified()?)
        .is_ok_and(|age| age > MAX_AGE))
}

fn agy_id(name: &str) -> Option<Uuid> {
    adk_runtime::services::agy_acp::session_files::is_native_session_id(name)
        .then(|| Uuid::parse_str(name).ok())
        .flatten()
}

pub(super) fn rollout_stem(name: &str) -> Option<&str> {
    let name = name.strip_prefix("rollout-")?;
    name.strip_suffix(".jsonl")
        .or_else(|| name.strip_suffix(".jsonl.zst"))
}

fn codex_id(name: &str) -> Option<Uuid> {
    let stem = rollout_stem(name)?;
    let start = stem.len().checked_sub(36)?;
    let id = stem.get(start..)?;
    (stem.as_bytes().get(start.checked_sub(1)?) == Some(&b'-'))
        .then(|| Uuid::parse_str(id).ok())
        .flatten()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    identity: (u64, u64),
    modified: SystemTime,
    changed: (i64, i64),
    links: u64,
    owner: u32,
    mode: u32,
    len: u64,
    dir: bool,
    socket: bool,
}

impl Stamp {
    fn at(_path: &Path, meta: &Metadata) -> io::Result<Self> {
        #[cfg(unix)]
        return Self::new(meta);
        #[cfg(windows)]
        {
            let _ = meta;
            let file = crate::services::platform::windows_file_stat::transcript_handle(
                _path, false, false,
            )?;
            Self::windows(&file)
        }
    }

    #[cfg(windows)]
    fn windows(file: &File) -> io::Result<Self> {
        use crate::services::platform::windows_file_stat as stat;
        use std::os::windows::fs::MetadataExt;
        let meta = stat::file(file)?;
        if meta.identity.1 == 0 || (!meta.is_file() && !meta.is_dir()) {
            return Err(invalid());
        }
        Ok(Self {
            identity: meta.identity,
            modified: meta.modified()?,
            changed: (meta.creation_time() as i64, meta.last_write_time() as i64),
            links: meta.links,
            owner: u32::from(stat::transcript_owned(file)),
            mode: meta.file_attributes(),
            len: meta.len(),
            dir: meta.is_dir(),
            socket: false,
        })
    }

    #[cfg(unix)]
    fn new(meta: &Metadata) -> io::Result<Self> {
        if meta.ino() == 0 || !(meta.is_dir() || meta.is_file() || meta.file_type().is_socket()) {
            return Err(invalid());
        }
        Ok(Self {
            identity: (meta.dev(), meta.ino()),
            modified: meta.modified()?,
            changed: (meta.ctime(), meta.ctime_nsec()),
            links: meta.nlink(),
            owner: meta.uid(),
            mode: meta.mode(),
            len: meta.len(),
            dir: meta.is_dir(),
            socket: meta.file_type().is_socket(),
        })
    }

    #[cfg(windows)]
    fn owned(&self) -> bool {
        self.owner != 0
    }

    #[cfg(unix)]
    fn owned(&self) -> bool {
        // SAFETY: geteuid has no arguments or memory preconditions.
        self.owner == unsafe { libc::geteuid() } && self.mode & 0o002 == 0
    }

    fn same_directory(&self, current: &Self) -> bool {
        self.dir
            && current.dir
            && self.identity == current.identity
            && self.owner == current.owner
            && self.mode == current.mode
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Candidate {
    path: PathBuf,
    id: Uuid,
    agy: bool,
    relay: bool,
    files: BTreeMap<PathBuf, Stamp>,
    ancestors: Vec<(PathBuf, (u64, u64))>,
}

fn snapshot(
    path: &Path,
    now: SystemTime,
    agy: bool,
    relay: bool,
) -> io::Result<BTreeMap<PathBuf, Stamp>> {
    let mut files = BTreeMap::new();
    let mut stack = vec![(path.to_path_buf(), 0)];
    let mut device = None;
    while let Some((next, depth)) = stack.pop() {
        if depth >= MAX_DEPTH || files.len() + stack.len() >= MAX_ENTRIES {
            return Err(invalid());
        }
        let name = next
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(invalid)?;
        if protected_name(name) {
            return Err(invalid());
        }
        let meta = read_optional(&next)?.ok_or_else(invalid)?;
        let stamp = Stamp::at(&next, &meta)?;
        if !old(&meta, now)? || (!stamp.dir && (!agy || cfg!(windows)) && stamp.links != 1) {
            return Err(invalid());
        }
        if stamp.socket
            && !(relay
                && next == path.join("relay").join(relay::SOCKET)
                && stamp.mode & 0o777 == 0o600)
        {
            return Err(invalid());
        }
        if !stamp.owned() || *device.get_or_insert(stamp.identity.0) != stamp.identity.0 {
            return Err(invalid());
        }
        if stamp.dir {
            if !agy {
                return Err(invalid());
            }
            for entry in fs::read_dir(&next)? {
                stack.push((entry?.path(), depth + 1));
            }
        }
        files.insert(next, stamp);
    }
    Ok(files)
}

fn protected(candidate: &Candidate, protection: &TranscriptProtection) -> bool {
    protection.ids.contains(&candidate.id) || pinned(&candidate.path, protection)
}

fn pinned(target: &Path, protection: &TranscriptProtection) -> bool {
    protection
        .paths
        .iter()
        .any(|path| path.starts_with(target) || target.starts_with(path))
}

fn candidates(
    home: &Path,
    now: SystemTime,
    provider: TranscriptProvider,
) -> io::Result<Vec<Candidate>> {
    let mut found = Vec::new();
    let home_meta = read_optional(home)?.ok_or_else(invalid)?;
    if !home_meta.is_dir() || !Stamp::at(home, &home_meta)?.owned() {
        return Err(invalid());
    }
    for ancestor in home.ancestors().skip(1) {
        if !read_optional(ancestor)?.is_some_and(|meta| meta.is_dir()) {
            return Err(invalid());
        }
    }
    let agy = matches!(provider, TranscriptProvider::Agy);
    let capture = |path: PathBuf, id| {
        Some(Candidate {
            ancestors: ancestor_ids(&path, home).ok()?,
            files: snapshot(&path, now, agy, false).ok()?,
            path,
            id,
            agy,
            relay: false,
        })
    };
    if !agy {
        for entry in fs::read_dir(home)? {
            let entry = entry?;
            if !entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(".codex"))
                || !entry.file_type()?.is_dir()
            {
                continue;
            }
            for root in ["sessions", "archived_sessions"] {
                let root = entry.path().join(root);
                if !read_optional(&root)?.is_some_and(|meta| meta.is_dir()) {
                    continue;
                }
                let mut stack = vec![(root, 0)];
                let mut seen = 0;
                while let Some((dir, depth)) = stack.pop() {
                    if depth >= MAX_DEPTH {
                        return Err(invalid());
                    }
                    for entry in fs::read_dir(dir)? {
                        seen += 1;
                        if seen > MAX_ENTRIES {
                            return Err(invalid());
                        }
                        let entry = entry?;
                        let name = entry.file_name();
                        let Some(name) = name.to_str() else { continue };
                        if protected_name(name) {
                            continue;
                        }
                        let kind = entry.file_type()?;
                        if kind.is_dir()
                            && read_optional(&entry.path())
                                .is_ok_and(|m| m.is_some_and(|m| m.is_dir()))
                        {
                            stack.push((entry.path(), depth + 1));
                        } else if kind.is_file()
                            && let Some(id) = codex_id(name)
                            && let Some(candidate) = capture(entry.path(), id)
                        {
                            found.push(candidate);
                        }
                    }
                }
            }
        }
        return Ok(found);
    }
    let mut held = HashSet::new();
    for profile in ["antigravity-cli", "antigravity-acp"] {
        let gemini = home.join(".gemini");
        if !read_optional(&gemini)?.is_some_and(|meta| meta.is_dir()) {
            continue;
        }
        let profile = gemini.join(profile);
        if !read_optional(&profile)?.is_some_and(|meta| meta.is_dir()) {
            continue;
        }
        for kind in ["brain", "conversations", "annotations"] {
            let root = profile.join(kind);
            if !read_optional(&root)?.is_some_and(|meta| meta.is_dir()) {
                continue;
            }
            for entry in fs::read_dir(root)?.take(MAX_ENTRIES + 1).enumerate() {
                let (index, entry) = entry;
                if index == MAX_ENTRIES {
                    return Err(invalid());
                }
                let entry = entry?;
                let name = entry.file_name();
                let Some(id) = name.to_str().and_then(|name| agy_artifact_id(kind, name)) else {
                    continue;
                };
                let is_dir = entry.file_type()?.is_dir();
                if (kind != "brain" || is_dir)
                    && let Some(candidate) = capture(entry.path(), id)
                {
                    found.push(candidate);
                } else {
                    held.insert(id);
                }
            }
        }
    }
    found.retain(|candidate| !held.contains(&candidate.id));
    Ok(found)
}

fn agy_artifact_id(kind: &str, name: &str) -> Option<Uuid> {
    match kind {
        "brain" => agy_id(name),
        "conversations" => agy_id(name).or_else(|| {
            [
                ".db",
                ".db-wal",
                ".db-shm",
                ".db-journal",
                ".meta",
                ".pb",
                ".json",
            ]
            .into_iter()
            .find_map(|suffix| agy_id(name.strip_suffix(suffix)?))
        }),
        "annotations" => agy_id(name).or_else(|| {
            [".pbtxt", ".pb", ".json"]
                .into_iter()
                .find_map(|suffix| agy_id(name.strip_suffix(suffix)?))
        }),
        _ => None,
    }
}

fn ancestor_ids(path: &Path, home: &Path) -> io::Result<Vec<(PathBuf, (u64, u64))>> {
    path.ancestors()
        .skip(1)
        .map(|ancestor| {
            let meta = read_optional(ancestor)?
                .filter(Metadata::is_dir)
                .ok_or_else(invalid)?;
            let stamp = Stamp::at(ancestor, &meta)?;
            if ancestor.starts_with(home) && !stamp.owned() {
                return Err(invalid());
            }
            Ok((ancestor.to_path_buf(), stamp.identity))
        })
        .collect()
}

#[cfg(unix)]
fn child_name(name: &OsStr) -> io::Result<CString> {
    let mut parts = Path::new(name).components();
    if parts.next() != Some(Component::Normal(name)) || parts.next().is_some() {
        return Err(invalid());
    }
    CString::new(name.as_bytes()).map_err(|_| invalid())
}

#[cfg(unix)]
fn open_child(parent: &File, name: &CString, dir: bool) -> io::Result<File> {
    let flags = libc::O_RDONLY
        | libc::O_CLOEXEC
        | libc::O_NOFOLLOW
        | libc::O_NONBLOCK
        | if dir { libc::O_DIRECTORY } else { 0 };
    // SAFETY: the parent fd remains open and CString supplies a NUL-terminated component.
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat succeeded and the new descriptor has no other Rust owner.
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[cfg(unix)]
fn open_directory(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
}

#[cfg(unix)]
fn unlink_verified(
    path: &Path,
    home: &Path,
    before: &Stamp,
    expected_ancestors: &[(PathBuf, (u64, u64))],
    verify: impl FnOnce(Option<&File>) -> bool,
) -> io::Result<Option<Stamp>> {
    let root = Path::new("/");
    let mut dir = open_directory(root)?;
    for (ancestor, identity) in expected_ancestors.iter().rev() {
        if ancestor != root {
            let name = child_name(ancestor.file_name().ok_or_else(invalid)?)?;
            dir = open_child(&dir, &name, true)?;
        }
        let current = Stamp::new(&dir.metadata()?)?;
        if !current.dir
            || current.identity != *identity
            || ancestor.starts_with(home) && !current.owned()
        {
            return Err(invalid());
        }
    }
    let name = child_name(path.file_name().ok_or_else(invalid)?)?;
    let leaf = (!before.socket)
        .then(|| open_child(&dir, &name, before.dir))
        .transpose()?;
    let current = || match &leaf {
        Some(file) => Stamp::new(&file.metadata()?),
        None => Stamp::new(&fs::symlink_metadata(path)?),
    };
    let equal = |current: Stamp| {
        if before.dir {
            before.same_directory(&current)
        } else {
            *before == current
        }
    };
    if !equal(current()?)
        || !verify(leaf.as_ref())
        || !equal(current()?)
        || ancestor_ids(path, home)? != expected_ancestors
        || !equal(if before.socket {
            Stamp::new(&fs::symlink_metadata(path)?)?
        } else {
            Stamp::new(&open_child(&dir, &name, before.dir)?.metadata()?)?
        })
    {
        return Err(invalid());
    }
    let flags = if before.dir { libc::AT_REMOVEDIR } else { 0 };
    // SAFETY: the verified parent fd and NUL-terminated component remain valid for unlinkat.
    if unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if before.dir || before.socket {
        return Ok(None);
    }
    let after = Stamp::new(&leaf.ok_or_else(invalid)?.metadata()?)?;
    let links = before.links.checked_sub(1).ok_or_else(invalid)?;
    if after
        != (Stamp {
            changed: after.changed,
            links,
            ..*before
        })
    {
        return Err(invalid());
    }
    Ok((links > 0).then_some(after))
}

#[cfg(windows)]
fn open_directory(path: &Path) -> io::Result<File> {
    crate::services::platform::windows_file_stat::transcript_handle(path, false, true)
}

#[cfg(windows)]
fn unlink_verified(
    path: &Path,
    home: &Path,
    before: &Stamp,
    expected: &[(PathBuf, (u64, u64))],
    verify: impl FnOnce(Option<&File>) -> bool,
) -> io::Result<Option<Stamp>> {
    use crate::services::platform::windows_file_stat as stat;
    use std::path::Prefix;
    if !matches!(home.components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(),Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        || !path.starts_with(home)
    {
        return Err(invalid());
    }
    let mut parents = Vec::new();
    for (parent, identity) in expected.iter().rev() {
        let dir = open_directory(parent)?;
        let stamp = Stamp::windows(&dir)?;
        if !stamp.dir || stamp.identity != *identity || (parent.starts_with(home) && !stamp.owned())
        {
            return Err(invalid());
        }
        parents.push(dir);
    }
    let file = stat::transcript_handle(path, true, true)?;
    let matches = || -> io::Result<bool> {
        let current = Stamp::windows(&file)?;
        Ok(current.owned()
            && if before.dir {
                before.same_directory(&current)
            } else {
                *before == current && current.links == 1
            })
    };
    if !matches()?
        || (!before.dir && file.try_lock().is_err())
        || !verify(Some(&file))
        || !matches()?
    {
        return Err(invalid());
    }
    stat::unlink_transcript(&file)?;
    drop(file);
    drop(parents);
    Ok(None)
}

fn latest<'a>(relinked: &'a BTreeMap<(u64, u64), Stamp>, scanned: &'a Stamp) -> &'a Stamp {
    relinked.get(&scanned.identity).unwrap_or(scanned)
}

fn codex_rollout(file: &File, candidate: &Candidate, held: &TranscriptProtection) -> bool {
    if candidate.path.extension().is_some_and(|ext| ext == "zst") {
        return zstd::stream::read::Decoder::new(file.take(2 * MAX_RECORD)).is_ok_and(
            |mut decoder| {
                decoder.window_log_max(27).is_ok() && codex_header(decoder, candidate.id, held)
            },
        );
    }
    codex_header(file, candidate.id, held)
}

fn codex_header(input: impl Read, expected: Uuid, held: &TranscriptProtection) -> bool {
    let mut line = String::new();
    if BufReader::new(input.take(MAX_RECORD))
        .read_line(&mut line)
        .is_err()
        || !line.ends_with('\n')
    {
        return false;
    }
    let Ok(event) = serde_json::from_str::<serde_json::Value>(&line) else {
        return false;
    };
    let parse = |value: &serde_json::Value| value.as_str().and_then(|id| Uuid::parse_str(id).ok());
    let payload = &event["payload"];
    let parents = [
        &payload["parent_thread_id"],
        &payload["source"]["subagent"]["thread_spawn"]["parent_thread_id"],
    ];
    event["type"] == "session_meta"
        && parse(&payload["id"]) == Some(expected)
        && parents.into_iter().all(|parent| {
            parent.is_null() || parse(parent).is_some_and(|parent| !held.ids.contains(&parent))
        })
}

#[derive(Clone, Copy)]
enum TranscriptProvider {
    Codex,
    Agy,
}

#[derive(Default)]
struct RuntimeCandidates {
    relays: Vec<Candidate>,
    scratch: Vec<Candidate>,
    publication: Option<File>,
}

#[cfg(unix)]
fn relay_bases(root: &Path) -> io::Result<BTreeMap<PathBuf, Stamp>> {
    let ar = root.join("ar");
    let mut bases = BTreeMap::new();
    if read_optional(&ar)?.is_some() {
        ancestor_ids(&ar.join("entry"), root)?;
        for entry in fs::read_dir(ar)? {
            if bases.len() >= MAX_ENTRIES {
                return Err(invalid());
            }
            let path = entry?.path();
            let meta = read_optional(&path)?
                .filter(Metadata::is_dir)
                .ok_or_else(invalid)?;
            bases.insert(path, Stamp::new(&meta)?);
        }
    }
    Ok(bases)
}

#[cfg(unix)]
fn runtime_candidates(
    root: &Path,
    now: SystemTime,
    held: &TranscriptProtection,
) -> io::Result<RuntimeCandidates> {
    if !root.is_absolute()
        || root
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(invalid());
    }
    let capture = |path: PathBuf, id, relay| {
        Some(Candidate {
            ancestors: ancestor_ids(&path, root).ok()?,
            files: snapshot(&path, now, true, relay).ok()?,
            path,
            id,
            agy: true,
            relay,
        })
    };
    let mut found = RuntimeCandidates::default();
    let mut busy = held.busy.clone();
    let bases = relay_bases(root)?;
    let mut unknown = false;
    for path in bases.keys() {
        let Some(id) = path
            .file_name()
            .and_then(OsStr::to_str)
            .and_then(|name| Uuid::parse_str(name).ok())
        else {
            unknown = true;
            continue;
        };
        let candidate = capture(path.clone(), id, true);
        let Ok((channel, released)) = relay::launch::retention_status(path, &held.ids) else {
            unknown = true;
            continue;
        };
        if !released || pinned(path, held) {
            busy.insert(channel);
        } else if !held.busy.contains(&channel) {
            found.relays.extend(candidate);
        }
    }
    let actors = root.join("agy_acp");
    if unknown || read_optional(&actors)?.is_none() {
        return Ok(found);
    }
    for actor in fs::read_dir(actors)? {
        let actor = actor?;
        if !actor
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u64>().ok())
            .is_some_and(|channel| !busy.contains(&channel))
        {
            continue;
        }
        let tmp = actor.path().join("tmp");
        let Ok(entries) = ancestor_ids(&tmp.join("entry"), root).and_then(|_| fs::read_dir(tmp))
        else {
            continue;
        };
        for entry in entries.take(MAX_ENTRIES).flatten() {
            found
                .scratch
                .extend(capture(entry.path(), Uuid::nil(), false));
        }
    }
    if !found.scratch.is_empty() {
        let publication = open_directory(root)?;
        if publication.try_lock().is_ok() && relay_bases(root)? == bases {
            found.publication = Some(publication);
        } else {
            found.scratch.clear();
        }
    }
    Ok(found)
}

pub(super) fn cleanup(
    home: &Path,
    runtime_root: &Path,
    now: SystemTime,
    stopping: impl Fn() -> bool,
    protection: impl FnOnce() -> (Option<TranscriptProtection>, Option<TranscriptProtection>),
) -> TranscriptCleanupReport {
    let mut report = TranscriptCleanupReport::default();
    if !home.is_absolute()
        || home
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return report;
    }
    let candidates = |provider| candidates(home, now, provider).unwrap_or_default();
    let codex = candidates(TranscriptProvider::Codex);
    let agy = candidates(TranscriptProvider::Agy);
    if (codex.is_empty()
        && agy.is_empty()
        && !runtime_root.join("ar").exists()
        && !runtime_root.join("agy_acp").exists())
        || stopping()
    {
        return report;
    }
    let (codex_known, agy_known) = protection();
    #[cfg(windows)]
    let runtime = RuntimeCandidates::default();
    #[cfg(unix)]
    let runtime = agy_known
        .as_ref()
        .and_then(|held| runtime_candidates(runtime_root, now, held).ok())
        .unwrap_or_default();
    let mut relinked = BTreeMap::new();
    for (candidates, known, home, _publication) in [
        (
            runtime.scratch,
            agy_known.as_ref(),
            runtime_root,
            runtime.publication,
        ),
        (runtime.relays, agy_known.as_ref(), runtime_root, None),
        (codex, codex_known.as_ref(), home, None),
        (agy, agy_known.as_ref(), home, None),
    ] {
        let Some(known) = known else { continue };
        for candidate in candidates {
            if stopping() {
                return report;
            }
            let _lifetime = if candidate.relay {
                let Ok(base) = open_directory(&candidate.path) else {
                    continue;
                };
                if base.try_lock().is_err() {
                    continue;
                }
                Some(base)
            } else {
                None
            };
            if protected(&candidate, known)
                || !ancestor_ids(&candidate.path, home).is_ok_and(|ids| ids == candidate.ancestors)
                || !snapshot(&candidate.path, now, candidate.agy, candidate.relay).is_ok_and(
                    |files| {
                        files.iter().eq(candidate
                            .files
                            .iter()
                            .map(|(path, stamp)| (path, latest(&relinked, stamp))))
                    },
                )
            {
                continue;
            }
            if !candidate.agy {
                let file = &candidate.files[&candidate.path];
                if unlink_verified(&candidate.path, home, file, &candidate.ancestors, |open| {
                    !stopping() && open.is_some_and(|file| codex_rollout(file, &candidate, known))
                })
                .is_ok()
                {
                    report.codex_deleted_files += 1;
                    report.codex_freed_bytes = report.codex_freed_bytes.saturating_add(file.len);
                }
                continue;
            }
            let mut removed = true;
            for (path, before) in candidate.files.iter().rev() {
                let before = *latest(&relinked, before);
                let expected = path
                    .ancestors()
                    .skip(1)
                    .take_while(|parent| parent.starts_with(&candidate.path))
                    .map(|parent| {
                        candidate
                            .files
                            .get(parent)
                            .filter(|stamp| stamp.dir)
                            .map(|stamp| (parent.to_path_buf(), stamp.identity))
                            .ok_or_else(invalid)
                    })
                    .chain(candidate.ancestors.iter().cloned().map(Ok))
                    .collect::<io::Result<Vec<_>>>();
                let Ok(after) = expected.and_then(|ancestors| {
                    unlink_verified(path, home, &before, &ancestors, |_| !stopping())
                }) else {
                    removed = false;
                    break;
                };
                if let Some(after) = after {
                    relinked.insert(after.identity, after);
                    continue;
                }
                relinked.remove(&before.identity);
                if !before.dir {
                    report.agy_freed_bytes = report.agy_freed_bytes.saturating_add(before.len);
                }
            }
            if removed && candidate.files[&candidate.path].dir {
                report.agy_deleted_dirs += 1;
            }
        }
    }
    report
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs::File;
    use std::os::unix::fs::symlink;

    fn both(
        known: TranscriptProtection,
    ) -> (Option<TranscriptProtection>, Option<TranscriptProtection>) {
        (Some(known.clone()), Some(known))
    }

    fn stamp(path: &Path, modified: SystemTime) {
        File::open(path).unwrap().set_modified(modified).unwrap();
    }

    #[test]
    fn scopes_candidates_to_old_exact_regular_transcripts_without_protected_children() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let now = SystemTime::now();
        let stale = now - Duration::from_secs(31 * 86_400);
        let recent = now - Duration::from_secs(29 * 86_400);
        let codex = home.join(".codex-test/sessions/2026");
        let brain = home.join(".gemini/antigravity-cli/brain");
        fs::create_dir_all(&codex).unwrap();
        let old_id = Uuid::from_u128(1);
        let old_path = codex.join(format!("rollout-2026-01-01T00-00-00-{old_id}.jsonl"));
        let recent_id = Uuid::from_u128(2);
        let recent_path = codex.join(format!("rollout-2026-01-01T00-00-00-{recent_id}.jsonl"));
        let history = codex.join("history.jsonl");
        let auth = codex.join("auth.json");
        let config = codex.join("config.toml");
        let credentials = codex.join("credentials-old.jsonl");
        let contents = |id| {
            format!(
                "{}\n",
                serde_json::json!({
                    "type": "session_meta", "payload": { "id": id },
                })
            )
        };
        let old_contents = contents(old_id);
        for (path, text) in [
            (&old_path, old_contents.clone()),
            (&recent_path, contents(recent_id)),
            (&history, "fixture".to_string()),
            (&auth, "fixture".to_string()),
            (&config, "fixture".to_string()),
            (&credentials, "fixture".to_string()),
        ] {
            fs::write(path, text).unwrap();
            stamp(path, stale);
        }
        stamp(&recent_path, recent);
        symlink(
            &old_path,
            codex.join(format!("rollout-link-{}.jsonl", Uuid::from_u128(3))),
        )
        .unwrap();
        let old_dir = brain.join("00000000-0000-4000-8000-000000000004");
        let protected_dir = brain.join("00000000-0000-4000-8000-000000000005");
        for (dir, name) in [
            (&old_dir, "conversation.md"),
            (&protected_dir, "settings.json"),
        ] {
            fs::create_dir_all(dir).unwrap();
            let path = dir.join(name);
            fs::write(&path, b"fixture").unwrap();
            stamp(&path, stale);
            stamp(dir, stale);
        }
        let changed = brain.join("00000000-0000-4000-8000-000000000006");
        fs::create_dir(&changed).unwrap();
        let newer = changed.join("conversation.md");
        fs::write(&newer, b"fixture").unwrap();
        stamp(&newer, recent);
        stamp(&changed, stale);
        let found: Vec<_> = candidates(&home, now, TranscriptProvider::Codex)
            .unwrap()
            .into_iter()
            .chain(candidates(&home, now, TranscriptProvider::Agy).unwrap())
            .collect();
        assert_eq!(
            found.iter().map(|item| &item.path).collect::<HashSet<_>>(),
            HashSet::from([&old_path, &old_dir])
        );
        let protection = TranscriptProtection {
            paths: HashSet::from([old_dir.join("conversation.md")]),
            ids: HashSet::from([old_id]),
            ..Default::default()
        };
        assert!(found.iter().all(|item| protected(item, &protection)));
        let guarded = cleanup(&home, &home, now, || false, || (None, None));
        assert_eq!(
            (guarded.codex_deleted_files, guarded.agy_deleted_dirs),
            (0, 0)
        );
        let guarded = cleanup(&home, &home, now, || false, || both(protection.clone()));
        assert_eq!(
            (guarded.codex_deleted_files, guarded.agy_deleted_dirs),
            (0, 0)
        );
        let deleted = cleanup(
            &home,
            &home,
            now,
            || false,
            || both(TranscriptProtection::default()),
        );
        assert_eq!(
            (deleted.codex_deleted_files, deleted.agy_deleted_dirs),
            (1, 1)
        );
        assert_eq!(
            (deleted.codex_freed_bytes, deleted.agy_freed_bytes),
            (old_contents.len() as u64, 7)
        );
        for preserved in [
            recent_path,
            history,
            auth,
            config,
            credentials,
            protected_dir,
            changed,
        ] {
            assert!(preserved.exists());
        }
    }
    #[test]
    fn cleans_old_owned_acp_artifacts_beside_active_and_recent_conversations() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let acp = home.join(".gemini/antigravity-acp");
        let cli = home.join(".gemini/antigravity-cli");
        let old = Uuid::parse_str("00000000-0000-4000-8000-000000000031").unwrap();
        let recent = Uuid::parse_str("00000000-0000-4000-8000-000000000029").unwrap();
        let active = Uuid::parse_str("00000000-0000-4000-8000-000000000088").unwrap();
        let now = SystemTime::now();
        let leaf = acp.join(format!("brain/{old}/artifact.metadata.json"));
        for (path, days) in [
            (leaf.clone(), 31),
            (acp.join(format!("conversations/{old}.db")), 31),
            (acp.join(format!("annotations/{old}.pbtxt")), 31),
            (cli.join(format!("conversations/{old}.pb")), 31),
            (acp.join(format!("conversations/{recent}.db")), 31),
            (acp.join(format!("conversations/{recent}.db-wal")), 29),
            (acp.join(format!("conversations/{active}.db")), 31),
        ] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::set_permissions(path.parent().unwrap(), fs::Permissions::from_mode(0o775)).unwrap();
            fs::write(&path, b"evidence").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o664)).unwrap();
            stamp(&path, now - Duration::from_secs(days * 86_400));
        }
        stamp(
            leaf.parent().unwrap(),
            now - Duration::from_secs(31 * 86_400),
        );
        let mut snapshots = 0;
        let report = cleanup(
            &home,
            &home,
            now,
            || false,
            || {
                snapshots += 1;
                both(TranscriptProtection {
                    ids: HashSet::from([active]),
                    ..Default::default()
                })
            },
        );
        assert_eq!(snapshots, 1);
        assert_eq!((report.agy_deleted_dirs, report.agy_freed_bytes), (1, 32));
        assert!(!leaf.exists());
        assert!(!cli.join(format!("conversations/{old}.pb")).exists());
        assert!(acp.join(format!("conversations/{recent}.db")).exists());
        assert!(acp.join(format!("conversations/{active}.db")).exists());
    }

    #[test]
    fn old_agy_build_hardlinks_only_unlink_conversation_names() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let brain = home.join(".gemini/antigravity-acp/brain");
        let dir = brain.join(Uuid::new_v4().to_string());
        let nested = dir.join("target");
        fs::create_dir_all(&nested).unwrap();
        let external = home.join("outside");
        fs::write(&external, b"outside stays").unwrap();
        fs::hard_link(&external, dir.join("external-a")).unwrap();
        fs::hard_link(&external, nested.join("external-b")).unwrap();
        let internal = dir.join("internal");
        fs::write(&internal, b"inside").unwrap();
        fs::hard_link(&internal, nested.join("internal-link")).unwrap();
        let other = brain.join(Uuid::new_v4().to_string());
        fs::create_dir_all(&other).unwrap();
        fs::hard_link(&internal, other.join("shared")).unwrap();
        let now = SystemTime::now();
        for path in [&external, &internal, &nested, &dir, &other] {
            stamp(path, now - Duration::from_secs(31 * 86_400));
        }
        let report = cleanup(
            &home,
            &home,
            now,
            || false,
            || both(TranscriptProtection::default()),
        );
        assert!(
            !dir.exists() && !other.exists(),
            "old conversation with hardlinks still exists"
        );
        assert_eq!(fs::read(&external).unwrap(), b"outside stays");
        assert_eq!(fs::metadata(external).unwrap().nlink(), 1);
        assert_eq!((report.agy_deleted_dirs, report.agy_freed_bytes), (2, 6));
    }

    #[test]
    fn new_hardlink_after_scan_preserves_the_candidate() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let dir = home
            .join(".gemini/antigravity-cli/brain")
            .join(Uuid::new_v4().to_string());
        fs::create_dir_all(&dir).unwrap();
        let leaf = dir.join("artifact");
        fs::write(&leaf, b"data").unwrap();
        let now = SystemTime::now();
        for path in [&leaf, &dir] {
            stamp(path, now - Duration::from_secs(31 * 86_400));
        }
        let external = home.join("added-link");
        let report = cleanup(
            &home,
            &home,
            now,
            || false,
            || {
                fs::hard_link(&leaf, &external).unwrap();
                both(TranscriptProtection::default())
            },
        );
        assert_eq!((report.agy_deleted_dirs, report.agy_freed_bytes), (0, 0));
        assert_eq!(fs::read(leaf).unwrap(), fs::read(external).unwrap());
    }

    #[test]
    fn a_shared_directory_cannot_authorize_transcript_removal() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let shared = home.join(".codex/sessions/shared");
        fs::create_dir_all(&shared).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
        let id = Uuid::from_u128(18);
        let file = shared.join(format!("rollout-2026-01-01T00-00-00-{id}.jsonl"));
        fs::write(
            &file,
            format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\"}}}}\n"),
        )
        .unwrap();
        let now = SystemTime::now();
        stamp(&file, now - Duration::from_secs(31 * 86_400));
        let report = cleanup(
            &home,
            &home,
            now,
            || false,
            || both(TranscriptProtection::default()),
        );
        assert_eq!(report.codex_deleted_files, 0);
        assert!(file.exists());
    }

    #[test]
    fn expired_subagent_rollout_is_kept_only_while_its_parent_is_protected() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let root = home.join(".codex/sessions/2026/09/27");
        fs::create_dir_all(&root).unwrap();
        let held = Uuid::from_u128(40);
        let gone = Uuid::from_u128(41);
        let now = SystemTime::now();
        let rollouts = [
            (Uuid::from_u128(42), gone, serde_json::Value::Null),
            (Uuid::from_u128(43), held, serde_json::Value::Null),
            (Uuid::from_u128(44), gone, serde_json::json!(held)),
        ]
        .map(|(id, spawn_parent, parent)| {
            let path = root.join(format!("rollout-2026-09-27T00-00-00-{id}.jsonl"));
            let header = serde_json::json!({
                "type": "session_meta",
                "payload": {
                    "id": id,
                    "parent_thread_id": parent,
                    "source": {"subagent": {"thread_spawn": {"parent_thread_id": spawn_parent}}},
                },
            });
            fs::write(&path, format!("{header}\n")).unwrap();
            stamp(&path, now - Duration::from_secs(31 * 86_400));
            path
        });
        let report = cleanup(
            &home,
            &home,
            now,
            || false,
            || {
                both(TranscriptProtection {
                    ids: HashSet::from([held]),
                    ..Default::default()
                })
            },
        );
        assert_eq!(report.codex_deleted_files, 1);
        assert!(!rollouts[0].exists());
        assert!(rollouts[1].exists() && rollouts[2].exists());
    }

    #[test]
    fn revalidates_after_a_path_is_replaced_while_protection_is_resolved() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let root = home.join(".codex/archived_sessions");
        fs::create_dir_all(&root).unwrap();
        let id = Uuid::from_u128(6);
        let path = root.join(format!("rollout-2026-01-01T00-00-00-{id}.jsonl"));
        fs::write(&path, b"old").unwrap();
        let now = SystemTime::now();
        let stale = now - Duration::from_secs(31 * 86_400);
        stamp(&path, stale);
        let report = cleanup(
            &home,
            &home,
            now,
            || false,
            || {
                fs::rename(&path, root.join("original")).unwrap();
                fs::write(&path, b"new").unwrap();
                stamp(&path, stale);
                both(TranscriptProtection::default())
            },
        );
        assert_eq!(report.codex_deleted_files, 0);
        assert_eq!(fs::read(path).unwrap(), b"new");
    }

    #[test]
    fn new_agy_write_seen_when_protection_is_resolved_preserves_every_file() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let id = "00000000-0000-4000-8000-000000000007";
        let directory = home.join(".gemini/antigravity-cli/brain").join(id);
        fs::create_dir_all(&directory).unwrap();
        let file = directory.join("conversation.md");
        fs::write(&file, "prior conversation").unwrap();
        let now = SystemTime::now();
        for path in [&directory, &file] {
            stamp(path, now - Duration::from_secs(31 * 86_400));
        }
        let mut reads = 0;
        let report = cleanup(
            &home,
            &home,
            now,
            || false,
            || {
                reads += 1;
                fs::write(&file, "new conversation").unwrap();
                both(TranscriptProtection::default())
            },
        );
        assert_eq!(reads, 1);
        assert_eq!((report.agy_deleted_dirs, report.agy_freed_bytes), (0, 0));
        assert_eq!(fs::read_to_string(&file).unwrap(), "new conversation");
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn an_expired_local_transcript_is_removed_but_current_protected_and_open_files_stay() {
        use std::fs::OpenOptions;
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let dir = home.join(".codex-test").join("sessions");
        fs::create_dir_all(&dir).unwrap();
        let now = SystemTime::now();
        let ids = [
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        ];
        let files = ids.map(|id| {
            let path = dir.join(format!("rollout-2027-01-01T00-00-00-{id}.jsonl"));
            fs::write(
                &path,
                format!(
                    "{}\n",
                    serde_json::json!({"type":"session_meta","payload":{"id":id}})
                ),
            )
            .unwrap();
            fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(now - MAX_AGE - Duration::from_secs(60))
                .unwrap();
            path
        });
        fs::OpenOptions::new()
            .write(true)
            .open(&files[1])
            .unwrap()
            .set_modified(now)
            .unwrap();
        let hold = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&files[3])
            .unwrap();
        let report = cleanup(
            &home,
            &home,
            now,
            || false,
            || {
                (
                    Some(TranscriptProtection {
                        ids: HashSet::from([ids[2]]),
                        ..Default::default()
                    }),
                    None,
                )
            },
        );
        assert_eq!(report.codex_deleted_files, 1);
        assert_eq!(files.map(|f| f.exists()), [false, true, true, true]);
        drop(hold);
    }
}

#[cfg(all(test, unix))]
mod relay_retention_tests {
    use super::*;
    use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
    use crate::db::dispatched_sessions::hosted_execution::test_support;
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::agy_acp::Launch;
    use crate::services::agy_acp::plan::RecordedStdio;
    use crate::services::agy_acp::relay::launch::{RelayLaunch, serve};
    use crate::services::hosted_launch::HostedLaunchEndpoint;
    use crate::services::session_host::ServerWitness;
    use std::sync::Arc;

    fn prepare(root: &Path, channel: u64) -> RelayLaunch {
        let mut owner = test_support::owner(&channel.to_string());
        owner.provider = "antigravity".into();
        owner.runtime_root = root.display().to_string();
        let plan = RecordedStdio {
            logical_channel: channel,
            core: Some(crate::services::agy_acp::plan::RelayCore {
                endpoint: HostedLaunchEndpoint {
                    execution_node: owner.owner_node.clone(),
                    config_key: "fixture".into(),
                    socket_addr: "/tmp/hosted-test.sock".into(),
                    session_name: "fixture".into(),
                },
                witness: Some(ServerWitness::for_test(1)),
            }),
            owner,
            identity: SessionIdentityKind::DiscordChannel,
            execution_nonce: Uuid::new_v4(),
        };
        let tmp = root.join(format!("agy_acp/{channel}/tmp"));
        fs::create_dir_all(&tmp).unwrap();
        let provider = Launch {
            program: "/usr/bin/true".into(),
            resolution: None,
            args: Vec::new(),
            cwd: root.into(),
            env: vec![("TMPDIR".into(), tmp.display().to_string())],
            unset_env: Vec::new(),
        };
        RelayLaunch::prepare(
            &root.join("ar"),
            plan,
            &provider,
            "fixture".into(),
            Path::new("/usr/bin/false"),
        )
        .unwrap()
    }

    async fn ended(root: &Path, channel: u64) -> RelayLaunch {
        let launch = prepare(root, channel);
        serve(&launch.dir().parent().unwrap().join("spec.json"), |_, _| {})
            .await
            .unwrap();
        launch
    }

    async fn evidence(
        root: &Path,
        pool: &sqlx::PgPool,
    ) -> (Option<TranscriptProtection>, Option<TranscriptProtection>) {
        let ids = super::super::super::protected_transcript_ids(
            Arc::new(pool.clone()),
            super::super::DB_WAIT,
        );
        super::super::protection(
            pool,
            root,
            Some("test-node"),
            ids,
            crate::services::process::recorded_group_gone,
        )
        .await
    }

    #[tokio::test]
    async fn prunes_expired_channel_tmp_except_during_launch_pg() {
        let home = tempfile::tempdir_in("/tmp").unwrap();
        let home = home.path().canonicalize().unwrap();
        let root = home.join(".adk/release");
        let _runtime = crate::config::set_agentdesk_root_for_test(&root);
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        ended(&root, 41).await;
        ended(&root, 42).await;
        let tmp = root.join("agy_acp/41/tmp");
        let expired = tmp.join("old");
        let recent = tmp.join("recent");
        let starting = root.join("agy_acp/42/tmp/old");
        for path in [&expired, &recent, &starting] {
            fs::write(path, b"data").unwrap();
        }
        let now = SystemTime::now() + Duration::from_secs(31 * 86_400);
        File::open(&recent).unwrap().set_modified(now).unwrap();
        let snapshot = evidence(&root, &pool).await;
        pool.close().await;
        db.drop().await;
        let publishing = File::open(&root).unwrap();
        publishing.lock_shared().unwrap();
        cleanup(&home, &root, now, || false, || snapshot.clone());
        assert_eq!(fs::read(&expired).unwrap(), b"data");
        drop(publishing);
        cleanup(
            &home,
            &root,
            now,
            || false,
            || {
                prepare(&root, 42);
                snapshot
            },
        );
        assert_eq!(fs::read(starting).unwrap(), b"data");
        assert_eq!(fs::read(recent).unwrap(), b"data");
        assert!(!expired.exists());
    }
}
