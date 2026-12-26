use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

use sqlx::PgPool;
use tokio::runtime::Handle;

use crate::config::session_hosts::ChannelEndpoint;
use crate::db::dispatched_sessions::hosted_execution::external::hold_bound_pg;
use crate::db::dispatched_sessions::hosted_execution::record::{
    AdoptedSource, HostedExecution, HostedState,
};
use crate::domain::host_observation::HostKind;
use crate::services::codex_tui::rollout_index;
use crate::services::session_host::herdr::pane_probe::{ProcessOs, current_conversation};
use crate::services::tui_o::shadow::{
    SourceId,
    capture::{SourceCapture, file_identity},
};

pub const EXTERNAL_OWNED: &str = "external_owned_session";
const CHILD_HEADER: u64 = 8 << 20;
const CUSTODY_WAIT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdoptedStanding {
    Live,
    Ended,
    Moved,
}

pub trait AdoptedPane: Send + Sync {
    fn standing(&self) -> Result<AdoptedStanding, String>;
}

pub type FindPane = fn(&HostedExecution) -> Option<Arc<dyn AdoptedPane>>;

struct Held {
    record: Arc<HostedExecution>,
    find_pane: FindPane,
    pool: PgPool,
    runtime: Handle,
}

struct Adopted {
    revision: u64,
    records: Vec<Held>,
}

static ADOPTED: Mutex<Adopted> = Mutex::new(Adopted {
    revision: 0,
    records: Vec::new(),
});

fn locked() -> std::sync::MutexGuard<'static, Adopted> {
    ADOPTED.lock().unwrap_or_else(PoisonError::into_inner)
}

fn find(matches: impl Fn(&HostedExecution) -> bool) -> Option<Arc<HostedExecution>> {
    let adopted = locked();
    let mut records = adopted.records.iter().map(|held| &held.record);
    records.find(|record| matches(record)).cloned()
}

pub fn revision() -> u64 {
    locked().revision
}

pub fn register(record: HostedExecution, find_pane: FindPane, pool: &PgPool) -> bool {
    if record.external().is_none() || record.state != HostedState::Bound {
        return false;
    }
    let Ok(runtime) = Handle::try_current() else {
        return false;
    };
    let mut adopted = locked();
    adopted
        .records
        .retain(|held| held.record.owner.channel_id != record.owner.channel_id);
    adopted.records.push(Held {
        record: Arc::new(record),
        find_pane,
        pool: pool.clone(),
        runtime,
    });
    adopted.revision += 1;
    true
}

pub fn retain_bound(provider: &str, read_at: u64, bound: &[HostedExecution]) {
    let mut adopted = locked();
    if adopted.revision == read_at {
        adopted
            .records
            .retain(|held| held.record.owner.provider != provider || bound.contains(&held.record));
    }
}

pub fn forget(nonce: &str) {
    let mut adopted = locked();
    adopted
        .records
        .retain(|held| held.record.execution_nonce != nonce);
    adopted.revision += 1;
}

pub async fn standing(record: &HostedExecution) -> Result<AdoptedStanding, String> {
    let find_pane = locked()
        .records
        .iter()
        .find(|held| *held.record == *record)
        .map(|held| held.find_pane)
        .ok_or("the adopted session is not held on this node")?;
    let pane = find_pane(record).ok_or("the adopted pane has no endpoint on this node")?;
    tokio::task::spawn_blocking(move || pane.standing())
        .await
        .map_err(|error| error.to_string())?
}

pub(crate) fn write_while_bound<T>(
    record: &HostedExecution,
    write: impl FnOnce() -> T,
) -> Option<T> {
    let (pool, runtime) = locked()
        .records
        .iter()
        .find(|held| *held.record == *record)
        .map(|held| (held.pool.clone(), held.runtime.clone()))?;
    let (grant, granted) = mpsc::sync_channel(1);
    let (written, finished) = tokio::sync::oneshot::channel::<()>();
    let record = record.clone();
    runtime.spawn(async move {
        match hold_bound_pg(&pool, &record).await {
            Ok(Some(custody)) => {
                if grant.send(()).is_ok() {
                    let _ = finished.await;
                }
                drop(custody);
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(%error, "adopted pane write custody unavailable"),
        }
    });
    granted.recv_timeout(CUSTODY_WAIT).ok()?;
    let result = write();
    drop(written);
    Some(result)
}

pub fn by_channel(channel: u64) -> Option<Arc<HostedExecution>> {
    find(|held| held.owner.channel_id.parse() == Ok(channel))
}

pub fn channel_name(channel: u64) -> Option<String> {
    let record = by_channel(channel)?;
    Some(record.external()?.channel_name.clone())
}

pub fn by_logical(logical: &str) -> Option<Arc<HostedExecution>> {
    find(|held| held.owner.logical_key == logical)
}

pub fn by_nonce(provider: &str, nonce: &str) -> Option<Arc<HostedExecution>> {
    find(|held| held.execution_nonce == nonce && held.owner.provider == provider)
}

pub fn of_bot(provider: &str, token_hash: &str) -> Vec<Arc<HostedExecution>> {
    let adopted = locked();
    let records = adopted.records.iter().map(|held| &held.record);
    records
        .filter(|record| {
            record.owner.provider == provider && record.owner.discord_token_hash == token_hash
        })
        .cloned()
        .collect()
}

pub fn endpoint(record: &HostedExecution) -> Option<ChannelEndpoint> {
    let at = record.location.as_ref()?;
    Some(ChannelEndpoint {
        host: HostKind::from_persisted(&at.host)?,
        key: at.endpoint_config_key.clone(),
        execution_node: at.execution_node.clone(),
        socket_path: at.socket_addr.clone().into(),
        herdr_home: PathBuf::new(),
        herdr_session: at.named_session.clone(),
    })
}

pub fn provider_root(record: &HostedExecution) -> Option<PathBuf> {
    let depth = match record.owner.provider.as_str() {
        "claude" => 2,
        _ => 4,
    };
    let transcript = Path::new(&record.external()?.transcript_path);
    transcript.ancestors().nth(depth).map(Path::to_path_buf)
}

pub(super) fn same_conversation(record: &HostedExecution, os: &dyn ProcessOs) -> Option<bool> {
    let sid = record.external()?.provider_session_id.as_str();
    let pid = record.expected.as_ref()?.provider_process.pid;
    let root = provider_root(record)?;
    let now = current_conversation(os, &record.owner.provider, pid, root.parent()?)?;
    Some(now == sid)
}

pub fn pin_transcript(session_id: &str, path: &Path) -> std::io::Result<AdoptedSource> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let meta = crate::services::tui_o::shadow::capture::stat::file(&file)?;
    let mut boundary = meta.len();
    let mut block = vec![0; 64 * 1024];
    while boundary > 0 {
        let start = boundary.saturating_sub(block.len() as u64);
        let part = &mut block[..(boundary - start) as usize];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(part)?;
        if let Some(at) = part.iter().rposition(|byte| *byte == b'\n') {
            boundary = start + at as u64 + 1;
            break;
        }
        boundary = start;
    }
    let mut pinned = AdoptedSource {
        session_id: session_id.to_owned(),
        path: path.to_string_lossy().into_owned(),
        file: file_identity(&meta),
        delivery_start: boundary,
        prefix_hash: String::new(),
    };
    pinned.prefix_hash = SourceCapture::open(source_id(&pinned), boundary)?.prefix_hash();
    Ok(pinned)
}

pub fn source_id(pinned: &AdoptedSource) -> SourceId {
    SourceId {
        session_id: pinned.session_id.clone(),
        path: pinned.path.clone().into(),
        dev: pinned.file.0,
        ino: pinned.file.1,
    }
}

pub fn parent_of(channel: u64, source: &SourceId) -> Option<SourceId> {
    let held = by_channel(channel)?;
    let adoption = held.external()?;
    (source.session_id != adoption.provider_session_id).then(|| source_id(&adoption.parent))
}

pub fn child_transcripts(
    provider: &str,
    session_id: &str,
    parent: &Path,
) -> std::io::Result<Vec<(String, PathBuf)>> {
    match provider {
        "claude" => claude_children(session_id, parent),
        _ => match parent.ancestors().nth(4) {
            Some(root) => rollout_index::descendants(root, session_id),
            None => Ok(Vec::new()),
        },
    }
}

fn claude_children(session_id: &str, parent: &Path) -> std::io::Result<Vec<(String, PathBuf)>> {
    let mut found = Vec::new();
    let mut dirs = vec![parent.with_extension("").join("subagents")];
    while let Some(dir) = dirs.pop() {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|ext| ext == "jsonl")
                && spawned_by(&path, session_id)?
                && let Some(agent) = path.file_stem().and_then(|stem| stem.to_str())
            {
                found.push((agent.to_owned(), path));
            }
        }
    }
    found.sort();
    Ok(found)
}

fn spawned_by(path: &Path, session_id: &str) -> std::io::Result<bool> {
    use std::io::{BufRead, BufReader, Read};
    let mut line = Vec::new();
    BufReader::new(std::fs::File::open(path)?.take(CHILD_HEADER)).read_until(b'\n', &mut line)?;
    Ok(serde_json::from_slice::<serde_json::Value>(&line)
        .is_ok_and(|row| row["isSidechain"] == true && row["sessionId"] == session_id))
}
