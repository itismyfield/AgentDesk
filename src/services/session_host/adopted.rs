use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use crate::config::session_hosts::ChannelEndpoint;
use crate::db::dispatched_sessions::hosted_execution::record::{
    AdoptedSource, HostedExecution, HostedState,
};
use crate::services::codex_tui::rollout_index;
use crate::services::tui_o::shadow::{
    SourceId,
    capture::{SourceCapture, file_identity},
};

pub const EXTERNAL_OWNED: &str = "external_owned_session";
const CHILD_HEADER: u64 = 8 << 20;

#[derive(Default)]
struct Adopted {
    revision: u64,
    records: Vec<Arc<HostedExecution>>,
}

static ADOPTED: Mutex<Adopted> = Mutex::new(Adopted {
    revision: 0,
    records: Vec::new(),
});

fn locked() -> std::sync::MutexGuard<'static, Adopted> {
    ADOPTED.lock().unwrap_or_else(PoisonError::into_inner)
}

fn find(matches: impl Fn(&HostedExecution) -> bool) -> Option<Arc<HostedExecution>> {
    locked().records.iter().find(|held| matches(held)).cloned()
}

pub fn revision() -> u64 {
    locked().revision
}

pub fn register(record: HostedExecution) -> bool {
    if record.external().is_none() || record.state != HostedState::Bound {
        return false;
    }
    let mut adopted = locked();
    adopted
        .records
        .retain(|held| held.owner.channel_id != record.owner.channel_id);
    adopted.records.push(Arc::new(record));
    adopted.revision += 1;
    true
}

pub fn retain_bound(provider: &str, read_at: u64, bound: &[HostedExecution]) {
    let mut adopted = locked();
    if adopted.revision == read_at {
        adopted
            .records
            .retain(|held| held.owner.provider != provider || bound.contains(held));
    }
}

pub fn forget(nonce: &str) {
    let mut adopted = locked();
    adopted.records.retain(|held| held.execution_nonce != nonce);
    adopted.revision += 1;
}

pub fn by_channel(channel: u64) -> Option<Arc<HostedExecution>> {
    find(|held| held.owner.channel_id.parse() == Ok(channel))
}

pub fn by_logical(logical: &str) -> Option<Arc<HostedExecution>> {
    find(|held| held.owner.logical_key == logical)
}

pub fn by_nonce(provider: &str, nonce: &str) -> Option<Arc<HostedExecution>> {
    find(|held| held.execution_nonce == nonce && held.owner.provider == provider)
}

pub fn of_bot(provider: &str, token_hash: &str) -> Vec<Arc<HostedExecution>> {
    let mut held = locked().records.clone();
    held.retain(|held| {
        held.owner.provider == provider && held.owner.discord_token_hash == token_hash
    });
    held
}

pub fn endpoint(record: &HostedExecution) -> Option<ChannelEndpoint> {
    let at = record.location.as_ref()?;
    Some(ChannelEndpoint {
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

pub fn pin_transcript(session_id: &str, path: &Path) -> std::io::Result<AdoptedSource> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let meta = file.metadata()?;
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
) -> Vec<(String, PathBuf)> {
    match provider {
        "claude" => claude_children(session_id, parent),
        _ => parent
            .ancestors()
            .nth(4)
            .map(|root| rollout_index::descendants(root, session_id))
            .unwrap_or_default(),
    }
}

fn claude_children(session_id: &str, parent: &Path) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    let mut dirs = vec![parent.with_extension("").join("subagents")];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                dirs.push(path);
            } else if path.extension().is_some_and(|ext| ext == "jsonl")
                && spawned_by(&path, session_id)
                && let Some(agent) = path.file_stem().and_then(|stem| stem.to_str())
            {
                found.push((agent.to_owned(), path));
            }
        }
    }
    found.sort();
    found
}

fn spawned_by(path: &Path, session_id: &str) -> bool {
    use std::io::{BufRead, BufReader, Read};
    let mut line = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| BufReader::new(file.take(CHILD_HEADER)).read_until(b'\n', &mut line))
        .is_ok()
        && serde_json::from_slice::<serde_json::Value>(&line)
            .is_ok_and(|row| row["isSidechain"] == true && row["sessionId"] == session_id)
}
