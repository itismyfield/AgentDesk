use std::collections::{BTreeMap, HashSet};
use std::ffi::{CString, OsStr};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, BufRead, BufReader, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::{
    ffi::OsStrExt,
    fs::{MetadataExt, OpenOptionsExt},
};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};
use uuid::Uuid;

const MAX_AGE: Duration = Duration::from_secs(30 * 86_400);
const MAX_RECORD: u64 = 1024 * 1024;
const MAX_ENTRIES: usize = 32_768;
const MAX_DEPTH: usize = 32;

#[derive(Default)]
pub struct TranscriptCleanupReport {
    pub codex_deleted_files: usize,
    pub codex_freed_bytes: u64,
    pub agy_deleted_dirs: usize,
    pub agy_freed_bytes: u64,
}

#[derive(Clone, Default)]
pub struct TranscriptProtection {
    pub paths: HashSet<PathBuf>,
    pub ids: HashSet<Uuid>,
}

fn invalid() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidData)
}

fn read_optional(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(invalid()),
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn protected_name(name: &str, agy: bool) -> bool {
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
        || agy && lower.ends_with(".json")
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

fn codex_id(name: &str) -> Option<Uuid> {
    let stem = name.strip_suffix(".jsonl")?.strip_prefix("rollout-")?;
    let start = stem.len().checked_sub(36)?;
    let id = stem.get(start..)?;
    (stem.as_bytes().get(start.checked_sub(1)?) == Some(&b'-'))
        .then(|| Uuid::parse_str(id).ok())
        .flatten()
}

#[derive(Debug, PartialEq, Eq)]
struct Stamp {
    identity: (u64, u64),
    modified: SystemTime,
    changed: (i64, i64),
    owner: u32,
    mode: u32,
    len: u64,
    dir: bool,
}

impl Stamp {
    fn new(meta: &Metadata) -> io::Result<Self> {
        if meta.ino() == 0 || !(meta.is_dir() || meta.is_file() && meta.nlink() == 1) {
            return Err(invalid());
        }
        Ok(Self {
            identity: (meta.dev(), meta.ino()),
            modified: meta.modified()?,
            changed: (meta.ctime(), meta.ctime_nsec()),
            owner: meta.uid(),
            mode: meta.mode(),
            len: meta.len(),
            dir: meta.is_dir(),
        })
    }

    fn owned(&self) -> bool {
        self.owner == unsafe { libc::geteuid() } && self.mode & 0o022 == 0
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
    files: BTreeMap<PathBuf, Stamp>,
    ancestors: Vec<(PathBuf, (u64, u64))>,
}

fn snapshot(path: &Path, now: SystemTime, agy: bool) -> io::Result<BTreeMap<PathBuf, Stamp>> {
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
        if protected_name(name, agy) {
            return Err(invalid());
        }
        let meta = read_optional(&next)?.ok_or_else(invalid)?;
        if !old(&meta, now)? {
            return Err(invalid());
        }
        let stamp = Stamp::new(&meta)?;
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
    protection.ids.contains(&candidate.id)
        || protection
            .paths
            .iter()
            .any(|path| path.starts_with(&candidate.path) || candidate.path.starts_with(path))
}

fn candidates(
    home: &Path,
    now: SystemTime,
    provider: TranscriptProvider,
) -> io::Result<Vec<Candidate>> {
    let mut found = Vec::new();
    let home_meta = read_optional(home)?.ok_or_else(invalid)?;
    if !home_meta.is_dir() || !Stamp::new(&home_meta)?.owned() {
        return Err(invalid());
    }
    for ancestor in home.ancestors().skip(1) {
        if !read_optional(ancestor)?.is_some_and(|meta| meta.is_dir()) {
            return Err(invalid());
        }
    }
    if matches!(provider, TranscriptProvider::Codex) {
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
                        if protected_name(name, false) {
                            continue;
                        }
                        let kind = entry.file_type()?;
                        if kind.is_dir() {
                            stack.push((entry.path(), depth + 1));
                        } else if kind.is_file()
                            && let Some(id) = codex_id(name)
                        {
                            let path = entry.path();
                            if let Ok(ancestors) = ancestor_ids(&path, home)
                                && let Ok(files) = snapshot(&path, now, false)
                            {
                                found.push(Candidate {
                                    path,
                                    id,
                                    agy: false,
                                    files,
                                    ancestors,
                                });
                            }
                        }
                    }
                }
            }
        }
        return Ok(found);
    }
    let mut brain = home.to_path_buf();
    for part in [".gemini", "antigravity-cli", "brain"] {
        brain.push(part);
        if !read_optional(&brain)?.is_some_and(|meta| meta.is_dir()) {
            return Ok(found);
        }
    }
    for entry in fs::read_dir(brain)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let Some(id) = entry.file_name().to_str().and_then(agy_id) else {
            continue;
        };
        let path = entry.path();
        if let Ok(ancestors) = ancestor_ids(&path, home)
            && let Ok(files) = snapshot(&path, now, true)
        {
            found.push(Candidate {
                path,
                id,
                agy: true,
                files,
                ancestors,
            });
        }
    }
    Ok(found)
}

fn ancestor_ids(path: &Path, home: &Path) -> io::Result<Vec<(PathBuf, (u64, u64))>> {
    path.ancestors()
        .skip(1)
        .map(|ancestor| {
            let meta = read_optional(ancestor)?
                .filter(Metadata::is_dir)
                .ok_or_else(invalid)?;
            let stamp = Stamp::new(&meta)?;
            if ancestor.starts_with(home) && !stamp.owned() {
                return Err(invalid());
            }
            Ok((ancestor.to_path_buf(), stamp.identity))
        })
        .collect()
}

fn child_name(name: &OsStr) -> io::Result<CString> {
    let mut parts = Path::new(name).components();
    if parts.next() != Some(Component::Normal(name)) || parts.next().is_some() {
        return Err(invalid());
    }
    CString::new(name.as_bytes()).map_err(|_| invalid())
}

fn open_child(parent: &File, name: &CString, dir: bool) -> io::Result<File> {
    let flags = libc::O_RDONLY
        | libc::O_CLOEXEC
        | libc::O_NOFOLLOW
        | libc::O_NONBLOCK
        | if dir { libc::O_DIRECTORY } else { 0 };
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn unlink_verified(
    path: &Path,
    home: &Path,
    before: &Stamp,
    expected_ancestors: &[(PathBuf, (u64, u64))],
    verify: impl FnOnce(&File) -> bool,
) -> io::Result<()> {
    let root = Path::new("/");
    let mut dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(root)?;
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
    let leaf = open_child(&dir, &name, before.dir)?;
    let equal = |current: Stamp| {
        if before.dir {
            before.same_directory(&current)
        } else {
            *before == current
        }
    };
    if !equal(Stamp::new(&leaf.metadata()?)?)
        || !verify(&leaf)
        || !equal(Stamp::new(&leaf.metadata()?)?)
        || ancestor_ids(path, home)? != expected_ancestors
        || !equal(Stamp::new(
            &open_child(&dir, &name, before.dir)?.metadata()?,
        )?)
    {
        return Err(invalid());
    }
    let flags = if before.dir { libc::AT_REMOVEDIR } else { 0 };
    if unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn codex_rollout(file: &File, expected: Uuid, held: &TranscriptProtection) -> bool {
    let mut line = String::new();
    if BufReader::new(file.take(MAX_RECORD))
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
    let parent = &payload["parent_thread_id"];
    event["type"] == "session_meta"
        && parse(&payload["id"]) == Some(expected)
        && (parent.is_null() || parse(parent).is_some_and(|parent| !held.ids.contains(&parent)))
        && payload["source"].get("subagent").is_none()
}

#[derive(Clone, Copy)]
pub enum TranscriptProvider {
    Codex,
    Agy,
}

pub fn cleanup(
    home: &Path,
    now: SystemTime,
    mut protection: impl FnMut(TranscriptProvider) -> Option<TranscriptProtection>,
) -> TranscriptCleanupReport {
    let mut report = TranscriptCleanupReport::default();
    if !home.is_absolute()
        || home
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return report;
    }
    for provider in [TranscriptProvider::Codex, TranscriptProvider::Agy] {
        let Ok(candidates) = candidates(home, now, provider) else {
            continue;
        };
        for candidate in candidates {
            let Some(known) = protection(provider) else {
                break;
            };
            if protected(&candidate, &known)
                || !ancestor_ids(&candidate.path, home).is_ok_and(|ids| ids == candidate.ancestors)
                || !snapshot(&candidate.path, now, candidate.agy)
                    .is_ok_and(|files| files == candidate.files)
            {
                continue;
            }
            if !candidate.agy {
                let file = &candidate.files[&candidate.path];
                if unlink_verified(&candidate.path, home, file, &candidate.ancestors, |open| {
                    protection(provider).is_some_and(|current| {
                        !protected(&candidate, &current)
                            && codex_rollout(open, candidate.id, &current)
                    })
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
                let expected = path
                    .ancestors()
                    .skip(1)
                    .map(|parent| {
                        candidate
                            .files
                            .get(parent)
                            .filter(|stamp| stamp.dir)
                            .map(|stamp| stamp.identity)
                            .or_else(|| {
                                candidate
                                    .ancestors
                                    .iter()
                                    .find(|pair| pair.0 == parent)
                                    .map(|pair| pair.1)
                            })
                            .map(|id| (parent.to_path_buf(), id))
                            .ok_or_else(invalid)
                    })
                    .collect::<io::Result<Vec<_>>>();
                if !expected.is_ok_and(|ancestors| {
                    unlink_verified(path, home, before, &ancestors, |_| {
                        protection(provider).is_some_and(|current| !protected(&candidate, &current))
                    })
                    .is_ok()
                }) {
                    removed = false;
                    break;
                }
                if !before.dir {
                    report.agy_freed_bytes = report.agy_freed_bytes.saturating_add(before.len);
                }
            }
            if removed {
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
        };
        assert!(found.iter().all(|item| protected(item, &protection)));
        let guarded = cleanup(&home, now, |_| None);
        assert_eq!(
            (guarded.codex_deleted_files, guarded.agy_deleted_dirs),
            (0, 0)
        );
        let guarded = cleanup(&home, now, |_| Some(protection.clone()));
        assert_eq!(
            (guarded.codex_deleted_files, guarded.agy_deleted_dirs),
            (0, 0)
        );
        let deleted = cleanup(&home, now, |_| Some(TranscriptProtection::default()));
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
        let report = cleanup(&home, now, |_| Some(TranscriptProtection::default()));
        assert_eq!(report.codex_deleted_files, 0);
        assert!(file.exists());
    }

    #[test]
    fn an_unknown_guard_snapshot_does_not_retry_for_every_old_file() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let root = home.join(".codex/archived_sessions");
        fs::create_dir_all(&root).unwrap();
        let now = SystemTime::now();
        for n in [22, 23] {
            let id = Uuid::from_u128(n);
            let path = root.join(format!("rollout-2026-01-01T00-00-00-{id}.jsonl"));
            fs::write(&path, b"fixture").unwrap();
            stamp(&path, now - Duration::from_secs(31 * 86_400));
        }
        let mut lookups = 0;
        let report = cleanup(&home, now, |provider| {
            assert!(matches!(provider, TranscriptProvider::Codex));
            lookups += 1;
            None
        });
        assert_eq!(lookups, 1);
        assert_eq!(report.codex_deleted_files, 0);
        assert_eq!(fs::read_dir(root).unwrap().count(), 2);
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
        let report = cleanup(&home, now, |provider| {
            assert!(matches!(provider, TranscriptProvider::Codex));
            fs::rename(&path, root.join("original")).unwrap();
            fs::write(&path, b"new").unwrap();
            stamp(&path, stale);
            Some(TranscriptProtection::default())
        });
        assert_eq!(report.codex_deleted_files, 0);
        assert_eq!(fs::read(path).unwrap(), b"new");
    }

    #[test]
    fn new_agy_activity_seen_at_the_delete_boundary_preserves_every_file() {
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
        let report = cleanup(&home, now, |provider| {
            assert!(matches!(provider, TranscriptProvider::Agy));
            reads += 1;
            Some(TranscriptProtection {
                paths: HashSet::new(),
                ids: (reads > 1)
                    .then(|| Uuid::parse_str(id).unwrap())
                    .into_iter()
                    .collect(),
            })
        });
        assert_eq!(reads, 2);
        assert_eq!((report.agy_deleted_dirs, report.agy_freed_bytes), (0, 0));
        assert_eq!(fs::read_to_string(&file).unwrap(), "prior conversation");
    }
}
