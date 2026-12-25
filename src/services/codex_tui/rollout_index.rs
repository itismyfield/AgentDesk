use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

pub mod summary_context;

const HEADER_SCAN_LINE_LIMIT: usize = 20;

const MAX_CACHED_ROOTS: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolloutSessionMeta {
    pub id: Option<String>,
    pub cwd: PathBuf,
    pub source: Option<Value>,
    pub parent_thread_id: Option<String>,
    pub originator: Option<String>,
}

impl RolloutSessionMeta {
    fn parent(&self) -> Option<&str> {
        let spawned = || {
            self.source
                .as_ref()?
                .pointer("/subagent/thread_spawn/parent_thread_id")?
                .as_str()
        };
        self.parent_thread_id.as_deref().or_else(spawned)
    }

    pub fn is_subagent(&self) -> bool {
        self.source
            .as_ref()
            .is_some_and(|source| source.get("subagent").is_some())
            || self.parent_thread_id.is_some()
    }

    pub fn is_tui_compatible(&self) -> bool {
        !self.is_subagent()
            && !self
                .source
                .as_ref()
                .and_then(Value::as_str)
                .is_some_and(|value| value == "exec")
            && !self
                .originator
                .as_deref()
                .is_some_and(|value| value == "codex_exec")
    }
}

#[derive(Debug, Clone)]
struct CachedFile {
    modified: SystemTime,
    len: u64,
    meta: Option<RolloutSessionMeta>,
}

#[derive(Debug, Clone, Default)]
struct RootIndex {
    signature: u64,
    dirs: Vec<PathBuf>,
    files: HashMap<PathBuf, CachedFile>,
    last_built_seq: u64,
}

#[derive(Default)]
struct IndexState {
    roots: HashMap<PathBuf, RootIndex>,
    seq: u64,
}

fn cache() -> &'static Mutex<IndexState> {
    static CACHE: OnceLock<Mutex<IndexState>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(IndexState::default()))
}

pub fn rollout_files_under(root: &Path) -> Vec<PathBuf> {
    rollout_files_matching(root, |_| true)
}
pub(super) fn rollout_files_matching(
    root: &Path,
    admitted: impl Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    let mut files = Vec::new();
    while let Some(path) = stack.pop() {
        if !admitted(&path) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !admitted(&path) {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if is_rollout_jsonl(&path) {
                files.push(path);
            }
        }
    }
    files
}

fn is_rollout_jsonl(path: &Path) -> bool {
    path.file_name()
        .and_then(|value| value.to_str())
        .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(".jsonl"))
}

pub fn archived_rollout(path: &Path) -> bool {
    if !path
        .extension()
        .is_some_and(|extension| extension == "jsonl")
    {
        return false;
    }
    let mut archive = path.as_os_str().to_os_string();
    archive.push(".zst");
    std::fs::symlink_metadata(archive).is_ok_and(|metadata| metadata.is_file())
}

pub fn read_rollout_session_meta(path: &Path) -> Option<RolloutSessionMeta> {
    read_session_meta(path).ok().flatten()
}

pub fn descendants(root: &Path, session_id: &str) -> std::io::Result<Vec<(String, PathBuf)>> {
    let mut proven: HashMap<_, _> = cached_indexed_rollouts(root)
        .into_iter()
        .filter_map(|rollout| Some((rollout.path, rollout.meta?)))
        .collect();
    let mut rollouts = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            if path.is_dir() {
                stack.push(path);
            } else if is_rollout_jsonl(&path) {
                let meta = match proven.remove(&path) {
                    Some(meta) => Some(meta),
                    None => read_session_meta(&path)?,
                };
                rollouts.extend(meta.map(|meta| (path, meta)));
            }
        }
    }
    let mut held = vec![session_id.to_owned()];
    let mut found = Vec::new();
    let mut next = 0;
    while let Some(parent) = held.get(next).cloned() {
        next += 1;
        for (path, meta) in &rollouts {
            if let Some(id) = &meta.id
                && meta.parent() == Some(parent.as_str())
                && !held.contains(id)
            {
                held.push(id.clone());
                found.push((id.clone(), path.clone()));
            }
        }
    }
    Ok(found)
}

pub fn rollout_is_subagent(path: &Path) -> bool {
    read_rollout_session_meta(path).is_some_and(|meta| meta.is_subagent())
}

fn read_session_meta(path: &Path) -> std::io::Result<Option<RolloutSessionMeta>> {
    let reader = std::io::BufReader::new(std::fs::File::open(path)?);
    for line in reader.split(b'\n').take(HEADER_SCAN_LINE_LIMIT) {
        if let Some(found) = header_line_meta(&line?) {
            return Ok(found);
        }
    }
    Ok(None)
}

fn strict_session_meta_from_header(
    file: impl std::io::Read,
) -> std::io::Result<Option<RolloutSessionMeta>> {
    let mut reader = std::io::BufReader::new(file);
    let mut line = Vec::new();
    for _ in 0..HEADER_SCAN_LINE_LIMIT {
        line.clear();
        if reader
            .by_ref()
            .take(64 * 1024 + 1)
            .read_until(b'\n', &mut line)?
            == 0
        {
            break;
        }
        if line.len() > 64 * 1024 {
            return Err(std::io::Error::other("oversized rollout header"));
        }
        if !line.ends_with(b"\n") {
            return Ok(None);
        }
        if let Some(found) = header_line_meta(&line) {
            return Ok(found);
        }
    }
    Ok(None)
}

pub(crate) fn strict_parent_session(path: &Path, session_id: &str) -> std::io::Result<()> {
    strict_parent_session_file(&std::fs::File::open(path)?, session_id)
}

fn strict_parent_session_file(file: &std::fs::File, session_id: &str) -> std::io::Result<()> {
    let meta = strict_session_meta_from_header(file)?
        .ok_or_else(|| std::io::Error::other("parent session_meta unavailable"))?;
    if meta.is_subagent() || meta.id.as_deref() != Some(session_id) {
        return Err(std::io::Error::other("parent session identity mismatch"));
    }
    Ok(())
}

fn header_line_meta(line: &[u8]) -> Option<Option<RolloutSessionMeta>> {
    let json = serde_json::from_slice::<Value>(line).ok()?;
    if json.get("type").and_then(Value::as_str) != Some("session_meta") {
        return None;
    }
    let payload = json.get("payload")?;
    let cwd = payload.get("cwd").and_then(Value::as_str).map(str::trim)?;
    let id = payload
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);
    if cwd.is_empty() {
        return Some(None);
    }
    Some(Some(RolloutSessionMeta {
        id,
        cwd: PathBuf::from(cwd),
        source: payload.get("source").cloned(),
        parent_thread_id: payload
            .get("parent_thread_id")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        originator: payload
            .get("originator")
            .and_then(Value::as_str)
            .map(ToString::to_string),
    }))
}

#[derive(Debug, Clone)]
pub struct IndexedRollout {
    pub path: PathBuf,
    pub modified: SystemTime,
    pub len: u64,
    pub meta: Option<RolloutSessionMeta>,
}

#[derive(Debug, Clone)]
struct TreeSignature {
    value: u64,
    dirs: Vec<PathBuf>,
}

fn discover_tree_signature(root: &Path) -> Option<TreeSignature> {
    let mut stack = vec![root.to_path_buf()];
    let mut visited_any = false;
    let mut dirs: Vec<PathBuf> = Vec::new();
    while let Some(path) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&path) else {
            if !visited_any {
                return None;
            }
            continue;
        };
        visited_any = true;
        dirs.push(path);
        for entry in entries.flatten() {
            let child = entry.path();
            if child.is_dir() {
                stack.push(child);
            }
        }
    }
    if !visited_any {
        return None;
    }
    let value = signature_from_dirs(&dirs)?;
    Some(TreeSignature { value, dirs })
}

fn signature_from_dirs(dirs: &[PathBuf]) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    if dirs.is_empty() {
        return None;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut dir_records: Vec<(PathBuf, Option<SystemTime>)> = Vec::new();
    for path in dirs {
        let dir_mtime = std::fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .ok();
        dir_records.push((path.clone(), dir_mtime));
    }
    dir_records.sort_by(|left, right| left.0.cmp(&right.0));
    for (path, mtime) in dir_records {
        path.hash(&mut hasher);
        match mtime {
            Some(time) => {
                1u8.hash(&mut hasher);
                if let Ok(dur) = time.duration_since(SystemTime::UNIX_EPOCH) {
                    dur.as_nanos().hash(&mut hasher);
                } else {
                    0u128.hash(&mut hasher);
                }
            }
            None => 0u8.hash(&mut hasher),
        }
    }
    Some(hasher.finish())
}

fn recent_rollout_membership_changed(index: &RootIndex) -> bool {
    for dir in rollout_membership_probe_dirs(index) {
        let Some(current) = rollout_membership_in_dir(&dir) else {
            return true;
        };
        let mut cached_files = index
            .files
            .keys()
            .filter(|path| path.parent() == Some(dir.as_path()))
            .cloned()
            .collect::<Vec<_>>();
        cached_files.sort();
        let mut cached_child_dirs = index
            .dirs
            .iter()
            .filter(|path| path.parent() == Some(dir.as_path()))
            .cloned()
            .collect::<Vec<_>>();
        cached_child_dirs.sort();
        if current.rollout_files != cached_files || current.child_dirs != cached_child_dirs {
            return true;
        }
    }
    false
}

fn rollout_membership_probe_dirs(index: &RootIndex) -> Vec<PathBuf> {
    let mut dirs = index.dirs.clone();
    dirs.sort();
    dirs.dedup();
    dirs
}

struct DirMembership {
    child_dirs: Vec<PathBuf>,
    rollout_files: Vec<PathBuf>,
}

fn rollout_membership_in_dir(dir: &Path) -> Option<DirMembership> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut child_dirs = Vec::new();
    let mut rollout_files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            child_dirs.push(path);
        } else if path.is_file() && is_rollout_jsonl(&path) {
            rollout_files.push(path);
        }
    }
    child_dirs.sort();
    rollout_files.sort();
    Some(DirMembership {
        child_dirs,
        rollout_files,
    })
}

pub fn cached_indexed_rollouts(root: &Path) -> Vec<IndexedRollout> {
    let canonical_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());

    let previous: Option<RootIndex> = {
        let state = lock_cache();
        state.roots.get(&canonical_root).cloned()
    };

    let warm_signature = previous
        .as_ref()
        .and_then(|index| signature_from_dirs(&index.dirs));
    let cold_signature = if previous.is_none()
        || previous
            .as_ref()
            .is_some_and(|index| warm_signature != Some(index.signature))
    {
        discover_tree_signature(root)
    } else {
        None
    };

    let Some(signature_state) = cold_signature.or_else(|| {
        warm_signature.map(|value| TreeSignature {
            value,
            dirs: previous
                .as_ref()
                .map(|index| index.dirs.clone())
                .unwrap_or_default(),
        })
    }) else {
        return scan_indexed_rollouts(root, None);
    };

    let mut signature_hit = previous
        .as_ref()
        .is_some_and(|index| index.signature == signature_state.value);
    if signature_hit
        && previous
            .as_ref()
            .is_some_and(recent_rollout_membership_changed)
    {
        signature_hit = false;
    }
    let previous_files = previous.map(|index| index.files);

    let results = match (signature_hit, previous_files) {
        (true, Some(previous_files)) => {
            scan_indexed_rollouts_from_paths(previous_files.keys(), Some(&previous_files))
        }
        (_, previous_files) => scan_indexed_rollouts(root, previous_files.as_ref()),
    };

    let mut files = HashMap::with_capacity(results.len());
    for item in &results {
        files.insert(
            item.path.clone(),
            CachedFile {
                modified: item.modified,
                len: item.len,
                meta: item.meta.clone(),
            },
        );
    }
    let dirs = if signature_hit {
        signature_state.dirs
    } else {
        discover_tree_signature(root)
            .map(|signature| signature.dirs)
            .unwrap_or(signature_state.dirs)
    };
    store_root(&canonical_root, signature_state.value, dirs, files);
    results
}

fn scan_indexed_rollouts(
    root: &Path,
    previous: Option<&HashMap<PathBuf, CachedFile>>,
) -> Vec<IndexedRollout> {
    scan_indexed_rollouts_from_paths(rollout_files_under(root).iter(), previous)
}

fn scan_indexed_rollouts_from_paths<'a, I>(
    paths: I,
    previous: Option<&HashMap<PathBuf, CachedFile>>,
) -> Vec<IndexedRollout>
where
    I: IntoIterator<Item = &'a PathBuf>,
{
    paths
        .into_iter()
        .filter_map(|path| {
            let metadata = std::fs::metadata(path).ok()?;
            let modified = metadata.modified().ok()?;
            let len = metadata.len();
            let meta = match previous.and_then(|prev| prev.get(path)) {
                Some(cached) if cached.modified == modified && cached.len == len => {
                    cached.meta.clone()
                }
                _ => read_rollout_session_meta(path),
            };
            Some(IndexedRollout {
                path: path.clone(),
                modified,
                len,
                meta,
            })
        })
        .collect()
}

pub(crate) fn complete_indexed_rollouts(root: &Path) -> std::io::Result<Vec<IndexedRollout>> {
    let mut stack = vec![root.to_path_buf()];
    let mut results = Vec::new();
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let path = entry?.path();
            let metadata = std::fs::metadata(&path)?;
            if metadata.is_dir() {
                stack.push(path);
                continue;
            }
            if !is_rollout_jsonl(&path) {
                continue;
            }
            let modified = metadata.modified()?;
            let len = metadata.len();
            let meta = strict_rollout_header(&path)?;
            results.push(IndexedRollout {
                path,
                modified,
                len,
                meta,
            });
        }
    }
    Ok(results)
}

fn strict_rollout_header(path: &Path) -> std::io::Result<Option<RolloutSessionMeta>> {
    let file = std::fs::File::open(path)?;
    #[cfg(any(test, feature = "test-support"))]
    if let Some(fault) = injected_header_reader(path) {
        return strict_session_meta_from_header(fault);
    }
    strict_session_meta_from_header(file)
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static FAILING_HEADER_READ: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
pub fn fail_header_reads_for_tests<T>(path: &Path, run: impl FnOnce() -> T) -> T {
    struct Restore(Option<PathBuf>);

    impl Drop for Restore {
        fn drop(&mut self) {
            FAILING_HEADER_READ.set(self.0.take());
        }
    }

    let _restore = Restore(FAILING_HEADER_READ.replace(Some(path.to_path_buf())));
    run()
}

#[cfg(any(test, feature = "test-support"))]
fn injected_header_reader(path: &Path) -> Option<impl Read> {
    struct FailingRead;
    impl Read for FailingRead {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("injected header read failure"))
        }
    }
    FAILING_HEADER_READ.with_borrow(|slot| (slot.as_deref() == Some(path)).then_some(FailingRead))
}

fn lock_cache() -> std::sync::MutexGuard<'static, IndexState> {
    cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn store_root(
    canonical_root: &Path,
    signature: u64,
    dirs: Vec<PathBuf>,
    files: HashMap<PathBuf, CachedFile>,
) {
    let mut state = lock_cache();
    state.seq = state.seq.wrapping_add(1);
    let seq = state.seq;
    state.roots.insert(
        canonical_root.to_path_buf(),
        RootIndex {
            signature,
            dirs,
            files,
            last_built_seq: seq,
        },
    );
    if state.roots.len() > MAX_CACHED_ROOTS {
        if let Some(victim) = state
            .roots
            .iter()
            .min_by_key(|(_, index)| index.last_built_seq)
            .map(|(path, _)| path.clone())
        {
            state.roots.remove(&victim);
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn reset_cache_for_tests() {
    let mut state = lock_cache();
    state.roots.clear();
    state.seq = 0;
}

#[cfg(any(test, feature = "test-support"))]
static CACHE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(any(test, feature = "test-support"))]
pub fn lock_cache_for_tests() -> std::sync::MutexGuard<'static, ()> {
    let guard = CACHE_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reset_cache_for_tests();
    guard
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::MutexGuard;

    fn lock_test() -> MutexGuard<'static, ()> {
        lock_cache_for_tests()
    }

    fn write_rollout(root: &Path, relative: &str, id: &str, cwd: &Path) -> PathBuf {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            format!(
                "{}\n",
                serde_json::json!({"type": "session_meta", "payload": {"id": id, "cwd": cwd}})
            ),
        )
        .unwrap();
        path
    }

    #[test]
    fn nested_header_read_failure_restores_the_outer_scan() {
        let _guard = lock_test();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let a = write_rollout(root, "one/rollout-a.jsonl", "a", root);
        let b = write_rollout(root, "two/rollout-b.jsonl", "b", root);
        let scan = |path: &Path| complete_indexed_rollouts(path.parent().unwrap());
        let assert_failed = |result: std::io::Result<Vec<IndexedRollout>>| {
            let error = result.expect_err("the scoped read fault must fail the whole scan");
            assert_eq!(error.to_string(), "injected header read failure");
        };
        let assert_meta = |path: &Path, id: Option<&str>| {
            let rows = scan(path).unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].path, path);
            assert_eq!(rows[0].meta.as_ref().and_then(|m| m.id.as_deref()), id);
        };

        fail_header_reads_for_tests(&a, || {
            assert_failed(complete_indexed_rollouts(root));
            assert_meta(&b, Some("b"));
            let inner = fail_header_reads_for_tests(&b, || {
                assert_meta(&a, Some("a"));
                scan(&b)
            });
            assert_failed(inner);
            assert_failed(scan(&a));
            assert_meta(&b, Some("b"));

            let unwind = std::panic::catch_unwind(|| {
                fail_header_reads_for_tests(&b, || panic!("interrupt header read fixture"));
            });
            assert!(unwind.is_err());
            assert_failed(scan(&a));
            assert_meta(&b, Some("b"));
        });

        assert_eq!(complete_indexed_rollouts(root).unwrap().len(), 2);
        assert_meta(&a, Some("a"));
        assert_meta(&b, Some("b"));
        std::fs::write(&b, br#"{"type":"session_meta","payload":"#).unwrap();
        assert_meta(&b, None);
        assert_eq!(complete_indexed_rollouts(root).unwrap().len(), 2);

        let absent = root.join("rollout-absent.jsonl");
        let error = fail_header_reads_for_tests(&absent, || strict_rollout_header(&absent));
        assert_eq!(error.unwrap_err().kind(), std::io::ErrorKind::NotFound);

        let mut line = vec![b' '; 64 * 1024];
        std::fs::write(&b, &line).unwrap();
        assert_meta(&b, None);
        line.push(b'\n');
        std::fs::write(&b, line).unwrap();
        let oversized = complete_indexed_rollouts(root).unwrap_err();
        assert_eq!(oversized.to_string(), "oversized rollout header");
    }

    #[test]
    fn torn_header_does_not_hide_a_complete_rollout_or_prove_a_parent() {
        let _guard = lock_test();
        let dir = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let good = write_rollout(dir.path(), "rollout-good.jsonl", "good", cwd.path());
        let torn = dir.path().join("rollout-torn.jsonl");
        let header =
            serde_json::json!({"type":"session_meta","payload":{"id":"torn","cwd":cwd.path()}})
                .to_string();
        for body in [header.as_str(), "{\"type\":\"session_meta\",\"payload\":"] {
            std::fs::write(&torn, body).unwrap();
            let found = complete_indexed_rollouts(dir.path())
                .expect("a torn EOF header must not fail discovery of complete siblings");
            assert_eq!(found.len(), 2);
            assert!(
                found
                    .iter()
                    .find(|row| row.path == torn)
                    .unwrap()
                    .meta
                    .is_none()
            );
            assert_eq!(
                found
                    .iter()
                    .find(|row| row.path == good)
                    .unwrap()
                    .meta
                    .as_ref()
                    .unwrap()
                    .id
                    .as_deref(),
                Some("good")
            );
            assert!(strict_parent_session(&torn, "torn").is_err());
            assert!(strict_parent_session(&good, "good").is_ok());
        }
    }

    #[test]
    fn same_leaf_rollout_membership_probe_discovers_addition_with_restored_dir_mtime() {
        let _guard = lock_test();
        let dir = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        write_rollout(dir.path(), "2026/05/rollout-a.jsonl", "s1", cwd.path());
        let leaf = dir.path().join("2026/05");
        let original_mtime = std::fs::metadata(&leaf).unwrap().modified().unwrap();
        let first = cached_indexed_rollouts(dir.path());
        assert_eq!(first.len(), 1);

        write_rollout(dir.path(), "2026/05/rollout-b.jsonl", "s2", cwd.path());
        filetime::set_file_mtime(&leaf, filetime::FileTime::from_system_time(original_mtime))
            .unwrap();

        let second = cached_indexed_rollouts(dir.path());
        assert_eq!(
            second.len(),
            2,
            "same-leaf rollout membership must invalidate the cached file list even when directory mtime is unchanged"
        );
    }
}
