use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};

use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use super::TuiRuntimeBinding;
use super::binding_context::{SpawnNonceMarker, launch_mode, observe_spawn_nonce_marker};
mod hosted_resume;
use crate::domain::file_sync::fsync_parent_dir;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::claude_tui::source_verify::{
    Observation, PinJudgment, SourceHistory, judge_pin, observe_transcript,
};
pub use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::shadow::capture::{Fingerprint, file_identity, stat};
pub(crate) use hosted_resume::hosted_launch;
use hosted_resume::resumes_under_new_execution;
pub use hosted_resume::{latest_logged_read, start_log_read};
pub const BINDING_EVENTS_DIR: &str = "binding_events";
pub mod claude_fold;
#[cfg(unix)]
pub(crate) use claude_fold::project_binding_history;
pub(crate) use claude_fold::published_claude_history;
pub use claude_fold::unverified_current_source;
pub(crate) use claude_fold::{binding_events_judged_since, binding_judgments};
pub mod codex;
mod environment;
mod log_record;
mod read_cache;
pub use environment::log_path;
pub(crate) fn log_stamp(channel_id: u64) -> Option<Fingerprint> {
    read_cache::stamp(&log_path(channel_id).ok()?).ok()?
}
pub use crate::domain::session_identity::BindingCause;
#[cfg(any(test, feature = "test-support"))]
pub use environment::{APPEND_FAULT, set_test_root, test_root};
use environment::{events_dir, fault};
use log_record::{Logged, LoggedRef};
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingTarget {
    Source(SourceId),
    Pending {
        payload_session_id: String,
        payload_transcript_path: Option<String>,
    },
    Resolved {
        pending_seq: u64,
        source: SourceId,
    },
    Rejected {
        payload_session_id: String,
        payload_transcript_path: Option<String>,
        reason: String,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingEvidence {
    pub hook_event: Option<String>,
    pub received_at: DateTime<Utc>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingEvent {
    pub seq: u64,
    pub channel_id: u64,
    pub provider: String,
    pub tmux_session: String,
    pub execution_nonce: Option<String>,
    pub old: Option<SourceId>,
    pub new: BindingTarget,
    pub cause: BindingCause,
    pub parent_hint: Option<SourceId>,
    pub evidence: BindingEvidence,
    pub committed_at: DateTime<Utc>,
}

impl BindingEvent {
    fn terminal_clear_at(&self) -> Option<DateTime<Utc>> {
        let clear = match self.new {
            BindingTarget::Pending { .. } => {
                self.evidence.hook_event.as_deref() == Some("session_start")
            }
            BindingTarget::Rejected { .. } => false,
            _ => true,
        };
        (clear && self.cause == BindingCause::Clear).then_some(self.evidence.received_at)
    }
}

type ClearNotice = (String, u64, DateTime<Utc>);
static CLEARS: LazyLock<tokio::sync::broadcast::Sender<ClearNotice>> =
    LazyLock::new(|| tokio::sync::broadcast::channel(128).0);

pub fn subscribe_clears() -> tokio::sync::broadcast::Receiver<ClearNotice> {
    CLEARS.subscribe()
}

pub fn latest_clear(channel: u64) -> io::Result<Option<DateTime<Utc>>> {
    let path = match log_path(channel) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let logs = lock_logs();
    if let Some(writer) = logs.get(&path).and_then(|log| log.writer.as_ref()) {
        return Ok(writer.last_clear);
    }
    let events = read_log::<BindingEvent>(&path)?;
    Ok(events
        .records
        .iter()
        .filter(|e| e.channel_id == channel)
        .filter_map(BindingEvent::terminal_clear_at)
        .max())
}

pub(crate) fn codex_supersedes_pending(later: &str, pending: &str) -> bool {
    !later.trim().is_empty() && !pending.trim().is_empty() && later != pending
}

#[derive(Debug)]
pub struct BindingPersistError {
    pub tmux_session: String,
    pub error: io::Error,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookSignal {
    pub event: String,
    pub source: Option<String>,
    pub transcript_path: Option<String>,
    pub received_at: DateTime<Utc>,
    pub published_at: Option<DateTime<Utc>>,
}
pub(crate) fn refreshes_source(event: &str) -> bool {
    matches!(event, "user_prompt_submit" | "stop" | "stop_failure")
}
impl HookSignal {
    #[cfg(any(test, feature = "test-support"))]
    pub fn from_payload_for_test(event: &str, payload: &serde_json::Value) -> Self {
        Self::from_payload(event, payload)
    }

    pub(crate) fn from_payload(event: &str, payload: &serde_json::Value) -> Self {
        let text = |key: &str| payload.get(key).and_then(|v| v.as_str()).map(str::to_owned);
        Self {
            event: event.to_owned(),
            source: text("source"),
            transcript_path: text("transcript_path"),
            received_at: Utc::now(),
            published_at: None,
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn cause_for_test(&self) -> BindingCause {
        self.cause()
    }

    pub(crate) fn cause(&self) -> BindingCause {
        if self.event != "session_start" {
            return BindingCause::Unknown;
        }
        match self.source.as_deref() {
            Some("startup") => BindingCause::Startup,
            Some("resume") => BindingCause::Resume,
            Some("clear") => BindingCause::Clear,
            Some("compact") => BindingCause::Compact,
            Some("fork") => BindingCause::Fork,
            _ => BindingCause::Unknown,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CauseSource {
    Hook(BindingCause),
    Launch,
    Observed,
}
#[derive(Clone, Copy, Debug)]
pub struct Proposal<'a> {
    pub channel_id: u64,
    pub provider: &'a str,
    pub tmux_session: &'a str,
    pub session_id: Option<&'a str>,
    pub path: &'a str,
    pub replaced: Option<(&'a str, Option<&'a str>)>,
    pub cause: CauseSource,
    pub hook: Option<&'a HookSignal>,
}
impl<'a> Proposal<'a> {
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_binding_for_test(
        channel_id: Option<u64>,
        tmux_session: &'a str,
        binding: &'a TuiRuntimeBinding,
        replaced: Option<&'a TuiRuntimeBinding>,
        cause: CauseSource,
    ) -> Option<Self> {
        Self::for_binding(channel_id, tmux_session, binding, replaced, cause)
    }

    pub(crate) fn for_binding(
        channel_id: Option<u64>,
        tmux_session: &'a str,
        binding: &'a TuiRuntimeBinding,
        replaced: Option<&'a TuiRuntimeBinding>,
        cause: CauseSource,
    ) -> Option<Self> {
        let provider = match binding.runtime_kind {
            RuntimeHandoffKind::ClaudeTui => "claude",
            RuntimeHandoffKind::CodexTui => "codex",
            _ => return None,
        };
        Some(Self {
            channel_id: channel_id.filter(|id| *id != 0)?,
            provider,
            tmux_session,
            session_id: binding.session_id.as_deref(),
            path: &binding.output_path,
            replaced: replaced.map(|old| (old.output_path.as_str(), old.session_id.as_deref())),
            cause,
            hook: None,
        })
    }
    fn session(&self) -> Option<&'a str> {
        self.session_id.map(str::trim).filter(|id| !id.is_empty())
    }
    fn payload_path(&self) -> Option<String> {
        let hook = self.hook.and_then(|hook| hook.transcript_path.clone());
        hook.or_else(|| Some(self.path.to_owned()))
    }
}
#[derive(Default)]
struct PaneState {
    current: Option<SourceId>,
    refreshed: Option<SourceId>,
    verified: bool,
    pinned_at: Option<DateTime<Utc>>,
    pending: Option<BindingEvent>,
    pending_published: Option<DateTime<Utc>>,
    rejected: Option<Logged>,
    nonce: Option<String>,
    claude: claude_fold::ClaudeFold,
}

impl PaneState {
    fn follows_clear(&self, next: &BindingEvent, published: Option<DateTime<Utc>>) -> bool {
        let (Some(start), BindingTarget::Source(source)) = (&self.rejected, &next.new) else {
            return false;
        };
        let event = &start.event;
        let nonce = next.execution_nonce.as_deref().filter(|id| !id.is_empty());
        matches!(&event.new,
            BindingTarget::Rejected { payload_session_id, payload_transcript_path, reason }
                if reason == "unproven_start"
                    && *payload_session_id == source.session_id
                    && payload_transcript_path.as_deref().map(Path::new) == Some(source.path.as_path()))
            && event.provider == "claude"
            && event.provider == next.provider
            && event.channel_id == next.channel_id
            && nonce.is_some()
            && event.execution_nonce.as_deref() == nonce
            && event.cause == BindingCause::Clear
            && event.evidence.hook_event.as_deref() == Some("session_start")
            && matches!((start.published_at, published), (Some(at), Some(later)) if at < later)
            && event.old.as_ref().is_some_and(|old| {
                old.session_id != source.session_id
                    && match next.cause {
                        BindingCause::Unknown => next.old.as_ref() == Some(old),
                        BindingCause::SameSessionVerified => next.old.as_ref() == Some(source),
                        _ => false,
                    }
            })
            && self.claude.history(nonce, false).complete
    }
}

#[derive(Clone, Copy)]
enum Plan<'a> {
    Stat(Option<&'a SourceId>),
    ForcePending,
    Verified(&'a SourceId),
    Rejected(&'a str),
    Reclaim(&'a SourceId),
}

#[derive(Default)]
struct Writer {
    last_seq: u64,
    last_clear: Option<DateTime<Utc>>,
    panes: HashMap<String, PaneState>,
    parents_synced: bool,
    poisoned: bool,
    tainted: bool,
}

struct ChannelLog {
    notify: watch::Sender<u64>,
    writer: Option<Writer>,
}

static LOGS: LazyLock<Mutex<HashMap<PathBuf, ChannelLog>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn lock_logs() -> MutexGuard<'static, HashMap<PathBuf, ChannelLog>> {
    LOGS.lock().unwrap_or_else(|poison| poison.into_inner())
}

fn channel_files(dir: &Path, extension: &str) -> io::Result<Vec<PathBuf>> {
    let files = match fs::read_dir(dir) {
        Ok(files) => files,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut paths = Vec::new();
    for file in files {
        let path = file?.path();
        if path.extension().is_some_and(|ext| ext == extension)
            && path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| stem.parse::<u64>().is_ok())
        {
            paths.push(path);
        }
    }
    Ok(paths)
}

pub(crate) fn resume_transcript_paths() -> io::Result<Vec<PathBuf>> {
    let mut paths = claude_fold::thread_resume_transcript_paths()?;
    for path in channel_files(&events_dir()?, "log")? {
        let read = parse_log::<Logged>(&path)?;
        if read.lines != read.records.len() as u64
            || read
                .records
                .iter()
                .zip(1..)
                .any(|(logged, seq)| logged.event.seq != seq)
        {
            return Err(io::Error::other("incomplete binding history"));
        }
        let writer = Writer::replay(&read);
        for pane in writer.panes.into_values() {
            if let Some(BindingTarget::Pending {
                payload_transcript_path: Some(path),
                ..
            }) = pane.pending.map(|event| event.new)
            {
                paths.push(PathBuf::from(path));
            }
        }
    }
    Ok(paths)
}

#[derive(Clone)]
struct LogRead<T = BindingEvent> {
    records: Vec<T>,
    lines: u64,
    complete_len: u64,
    total_len: u64,
}

fn read_log<T: DeserializeOwned + Send + Sync + 'static>(
    path: &Path,
) -> io::Result<std::sync::Arc<LogRead<T>>> {
    read_cache::read(path, parse_log::<T>)
}

fn parse_log<T: DeserializeOwned>(path: &Path) -> io::Result<LogRead<T>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    let complete = bytes
        .iter()
        .rposition(|b| *b == b'\n')
        .map_or(0, |at| at + 1);
    let (mut records, mut lines) = (Vec::new(), 0);
    for line in bytes[..complete]
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
    {
        lines += 1;
        match serde_json::from_slice(line) {
            Ok(record) => records.push(record),
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "skipping unreadable binding event");
            }
        }
    }
    let (complete_len, total_len) = (complete as u64, bytes.len() as u64);
    Ok(LogRead {
        records,
        lines,
        complete_len,
        total_len,
    })
}

pub fn binding_events_since(channel_id: u64, after_seq: u64) -> io::Result<Vec<BindingEvent>> {
    let events = binding_events_judged_since(channel_id, after_seq)?;
    Ok(events.into_iter().map(|(event, _)| event).collect())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Corrupt {
    pub line: u64,
    pub kind: CorruptKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CorruptKind {
    Unparseable,
    SeqGap { expected: u64, found: u64 },
    PathMismatch,
}

pub fn records_strict(channel_id: u64) -> io::Result<Result<Vec<BindingEvent>, Corrupt>> {
    records_strict_at(&log_path(channel_id)?)
}

pub(super) fn strict_reader(channel: u64) -> Option<impl FnOnce() -> Option<Vec<BindingEvent>>> {
    let path = log_path(channel).ok()?;
    Some(move || records_strict_at(&path).ok()?.ok())
}

pub(crate) fn records_strict_at(path: &Path) -> io::Result<Result<Vec<BindingEvent>, Corrupt>> {
    let _logs = lock_logs();
    read_cache::read_by_content(path, strict_records)
}

fn strict_records(bytes: &[u8]) -> Result<Vec<BindingEvent>, Corrupt> {
    let complete = bytes
        .iter()
        .rposition(|b| *b == b'\n')
        .map_or(0, |at| at + 1);
    let lines = bytes[..complete].split(|b| *b == b'\n');
    let mut records = Vec::new();
    for (line, text) in (1..).zip(lines.filter(|l| !l.is_empty())) {
        let Ok(record) = serde_json::from_slice::<BindingEvent>(text) else {
            let kind = CorruptKind::Unparseable;
            return Err(Corrupt { line, kind });
        };
        if record.seq != line {
            let (expected, found) = (line, record.seq);
            let kind = CorruptKind::SeqGap { expected, found };
            return Err(Corrupt { line, kind });
        }
        records.push(record);
    }
    Ok(records)
}

pub fn subscribe_binding_events(channel_id: u64) -> io::Result<watch::Receiver<u64>> {
    let path = log_path(channel_id)?;
    let mut logs = lock_logs();
    if let Some(log) = logs.get(&path) {
        return Ok(log.notify.subscribe());
    }
    let last = read_log::<BindingEvent>(&path)?
        .records
        .iter()
        .map(|r| r.seq)
        .max();
    let notify = watch::channel(last.unwrap_or(0)).0;
    let log = logs.entry(path).or_insert(ChannelLog {
        notify,
        writer: None,
    });
    Ok(log.notify.subscribe())
}

pub(crate) fn admit_committed_seq<R>(
    channel_id: u64,
    expected: u64,
    hand_off: impl FnOnce() -> R,
) -> io::Result<Option<R>> {
    let path = log_path(channel_id)?;
    let mut logs = lock_logs();
    let Some(log) = logs.get_mut(&path) else {
        return Ok(None);
    };
    let writer = ensure_writer_loaded(log, &path)?;
    Ok((!writer.poisoned && !writer.tainted && writer.last_seq == expected).then(hand_off))
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn admission_mutex_held_for_tests() -> bool {
    matches!(LOGS.try_lock(), Err(std::sync::TryLockError::WouldBlock))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Committed {
    Appended,
    Unchanged,
    Stale,
    Anomaly,
    Recheck,
}

enum Planned {
    Append(Box<BindingEvent>, bool, Option<DateTime<Utc>>),
    Keep(Committed),
}

pub fn record_source(proposal: &Proposal) -> io::Result<Committed> {
    commit(proposal, Plan::Stat(None))
}

pub(crate) fn record_claude_launch(proposal: &Proposal) -> io::Result<Committed> {
    let Some(session) = proposal.session() else {
        return Ok(Committed::Anomaly);
    };
    let pin = pinned_source_at(proposal.channel_id, proposal.tmux_session)?;
    let path = Path::new(proposal.path);
    let opened = observe_transcript(path);
    let seen = Observation::Opened(opened.as_ref());
    let (source, at) = pin.unzip();
    match judge_pin(source.as_ref(), at.flatten(), session, path, seen) {
        PinJudgment::Verified(source) => commit(proposal, Plan::Stat(Some(&source))),
        PinJudgment::Pending => record_pending(proposal).map(|pending| match pending {
            PendingRecord::Recorded => Committed::Appended,
            PendingRecord::AlreadyPending => Committed::Unchanged,
        }),
        PinJudgment::Recheck => Ok(Committed::Recheck),
        _ => Ok(Committed::Anomaly),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingRecord {
    Recorded,
    AlreadyPending,
}

pub fn record_pending(proposal: &Proposal) -> io::Result<PendingRecord> {
    match commit(proposal, Plan::ForcePending)? {
        Committed::Appended => Ok(PendingRecord::Recorded),
        _ => Ok(PendingRecord::AlreadyPending),
    }
}

pub fn record_verified(proposal: &Proposal, source: &SourceId) -> io::Result<Committed> {
    commit(proposal, Plan::Verified(source))
}

pub(crate) fn judge_moved(proposal: &Proposal) -> io::Result<Committed> {
    commit_with(proposal.channel_id, |writer| {
        let stat = stat::path(proposal.path).map(|meta| file_identity(&meta));
        Planned::Keep(
            match writer.pin_judgment(proposal, Observation::Stat(stat)) {
                PinJudgment::Anomaly => Committed::Anomaly,
                PinJudgment::Recheck => Committed::Recheck,
                _ => Committed::Stale,
            },
        )
    })
}

pub(crate) fn record_reclaim(proposal: &Proposal, source: &SourceId) -> io::Result<bool> {
    commit(proposal, Plan::Reclaim(source)).map(|committed| committed == Committed::Appended)
}

pub(crate) fn record_rejected(proposal: &Proposal, reason: &str) -> io::Result<bool> {
    commit(proposal, Plan::Rejected(reason)).map(|c| c == Committed::Appended)
}

pub fn pending_seq(channel_id: u64, tmux_session: &str, session: &str) -> Option<u64> {
    let path = log_path(channel_id).ok()?;
    let logs = lock_logs();
    let writer = logs.get(&path)?.writer.as_ref()?;
    let pending = writer.panes.get(tmux_session)?.pending.as_ref()?;
    let same = matches!(&pending.new, BindingTarget::Pending { payload_session_id: id, .. } if id == session);
    same.then_some(pending.seq)
}

pub fn pinned_source(channel_id: u64, tmux_session: &str) -> io::Result<Option<SourceId>> {
    Ok(pinned_source_at(channel_id, tmux_session)?.map(|(pin, _)| pin))
}

pub(crate) type PinnedAt = (SourceId, Option<DateTime<Utc>>);

pub(crate) fn pinned_source_at(
    channel_id: u64,
    tmux_session: &str,
) -> io::Result<Option<PinnedAt>> {
    Ok(claude_history_at(channel_id, tmux_session, None)?.0)
}

pub fn claude_history(
    channel_id: u64,
    tmux_session: &str,
    nonce: Option<&str>,
) -> io::Result<(Option<SourceId>, SourceHistory)> {
    let (pin, history) = claude_history_at(channel_id, tmux_session, nonce)?;
    Ok((pin.map(|(pin, _)| pin), history))
}

pub fn claude_history_at(
    channel_id: u64,
    tmux_session: &str,
    nonce: Option<&str>,
) -> io::Result<(Option<PinnedAt>, SourceHistory)> {
    let mut found = (None, SourceHistory::default());
    commit_with(channel_id, |writer| {
        let pane = writer.panes.get(tmux_session);
        let pin = pane.filter(|pane| pane.verified).and_then(|pane| {
            let pinned_at = pane.pinned_at;
            Some((pane.current.clone()?, pinned_at))
        });
        let history = match pane {
            Some(pane) => pane.claude.history(nonce, writer.tainted),
            None => claude_fold::ClaudeFold::default().history(nonce, writer.tainted),
        };
        found = (pin, history);
        Planned::Keep(Committed::Unchanged)
    })?;
    Ok(found)
}

fn commit(proposal: &Proposal, mode: Plan) -> io::Result<Committed> {
    commit_with(proposal.channel_id, |writer| writer.plan(proposal, mode))
}

fn ensure_writer_loaded<'a>(log: &'a mut ChannelLog, path: &Path) -> io::Result<&'a mut Writer> {
    if log.writer.is_none() {
        let writer = Writer::load(path)?;
        let last = writer.last_seq;
        log.notify.send_if_modified(|seen| {
            let moved = *seen < last;
            *seen = (*seen).max(last);
            moved
        });
        log.writer = Some(writer);
    }
    log.writer
        .as_mut()
        .ok_or_else(|| io::Error::other("binding writer was not loaded"))
}

fn commit_with(
    channel_id: u64,
    plan: impl FnOnce(&mut Writer) -> Planned,
) -> io::Result<Committed> {
    let path = log_path(channel_id)?;
    let mut logs = lock_logs();
    let log = logs.entry(path.clone()).or_insert_with(|| ChannelLog {
        notify: watch::channel(0).0,
        writer: None,
    });
    let writer = ensure_writer_loaded(log, &path)?;
    let (record, verified, published_at) = match plan(writer) {
        Planned::Append(record, verified, published_at) => (record, verified, published_at),
        Planned::Keep(committed) => return Ok(committed),
    };
    if let Err(error) = writer.append(&path, &record, verified, published_at) {
        if writer.poisoned {
            log.writer = None;
        }
        return Err(error);
    }
    writer.apply(&record, verified, published_at);
    if let Some(at) = record.terminal_clear_at() {
        let _ = CLEARS.send((record.provider.clone(), channel_id, at));
    }
    log.notify.send_replace(record.seq);
    Ok(Committed::Appended)
}

fn source_id(session: Option<&str>, path: &str, (dev, ino): (u64, u64)) -> SourceId {
    SourceId {
        session_id: session.unwrap_or_default().to_owned(),
        path: PathBuf::from(path),
        dev,
        ino,
    }
}

fn same_source(
    current: &SourceId,
    session: Option<&str>,
    path: &str,
    file: Option<(u64, u64)>,
) -> bool {
    current.path == Path::new(path)
        && session.is_none_or(|id| current.session_id.is_empty() || current.session_id == id)
        && file.is_none_or(|file| file == (current.dev, current.ino))
}

fn pending_matches(pending: &BindingEvent, session: Option<&str>, path: &str) -> bool {
    let BindingTarget::Pending {
        payload_session_id,
        payload_transcript_path,
    } = &pending.new
    else {
        return false;
    };
    session.is_some_and(|id| id == payload_session_id)
        || payload_transcript_path.as_deref() == Some(path)
}

impl Writer {
    fn load(path: &Path) -> io::Result<Self> {
        let dir = path
            .parent()
            .ok_or_else(|| io::Error::other("binding event log has no directory"))?;
        match fs::create_dir(dir) {
            Err(error) if !(error.kind() == io::ErrorKind::AlreadyExists && dir.is_dir()) => {
                return Err(error);
            }
            _ => {}
        }
        let read = read_log::<Logged>(path)?;
        if read.total_len > 0 {
            let file = OpenOptions::new().write(true).open(path)?;
            if read.complete_len < read.total_len {
                read_cache::invalidate(path);
                file.set_len(read.complete_len)?;
            }
            fault("reload")?;
            file.sync_all()?;
            fsync_parent_dir(path)?;
            fsync_parent_dir(dir)?;
        }
        Ok(Self::replay(&read))
    }

    fn replay(read: &LogRead<Logged>) -> Self {
        let mut writer = Self {
            last_seq: read.lines,
            last_clear: None,
            panes: HashMap::new(),
            parents_synced: read.total_len > 0,
            poisoned: false,
            tainted: false,
        };
        let mut next = 1;
        for logged in &read.records {
            writer.tainted |= logged.event.seq != next;
            next = logged.event.seq + 1;
            writer.apply(&logged.event, logged.verified, logged.published_at);
        }
        if read.lines >= next {
            writer
                .panes
                .values_mut()
                .for_each(|pane| pane.claude.taint());
            writer.tainted = true;
        }
        writer
    }

    fn apply(
        &mut self,
        record: &BindingEvent,
        verified: bool,
        published_at: Option<DateTime<Utc>>,
    ) -> bool {
        self.last_seq = self.last_seq.max(record.seq);
        if let Some(at) = record.terminal_clear_at() {
            self.last_clear = self.last_clear.max(Some(at));
        }
        let tainted = std::mem::take(&mut self.tainted);
        if tainted {
            self.panes.values_mut().for_each(|pane| pane.claude.taint());
        }
        let pane = self.panes.entry(record.tmux_session.clone()).or_default();
        if record.execution_nonce.is_some() {
            if pane.nonce != record.execution_nonce {
                pane.refreshed = None;
            }
            pane.nonce = record.execution_nonce.clone();
        }
        let mut reclaimed = false;
        if record.provider == "claude" {
            let step = claude_fold::step(record, published_at, Some(pane), verified);
            reclaimed = step == claude_fold::Step::Reclaim;
            if step == claude_fold::Step::Switch || reclaimed {
                (pane.pending, pane.pending_published) = (None, None);
            }
            pane.claude
                .apply(record, verified, published_at, step, tainted);
        }
        if !verified
            || record.cause != BindingCause::Unknown
            || record
                .evidence
                .hook_event
                .as_deref()
                .is_none_or(|hook| hook == "session_start" || refreshes_source(hook))
            || !pane.follows_clear(record, published_at)
        {
            pane.rejected = None;
        }
        match &record.new {
            BindingTarget::Source(source) => {
                if verified
                    && record.cause == BindingCause::SameSessionVerified
                    && record
                        .evidence
                        .hook_event
                        .as_deref()
                        .is_some_and(refreshes_source)
                {
                    pane.refreshed = Some(source.clone());
                } else if pane.current.as_ref() != Some(source) {
                    pane.refreshed = None;
                }
                pane.current = Some(source.clone());
                pane.verified = verified;
                pane.pinned_at = Some(record.committed_at);
            }
            BindingTarget::Pending { .. } => {
                (pane.pending, pane.pending_published) = (Some(record.clone()), published_at);
            }
            BindingTarget::Resolved {
                pending_seq,
                source,
            } => {
                pane.current = Some(source.clone());
                pane.verified = verified;
                pane.pinned_at = Some(record.committed_at);
                if pane.pending.as_ref().is_some_and(|p| p.seq == *pending_seq) {
                    (pane.pending, pane.pending_published) = (None, None);
                }
            }
            BindingTarget::Rejected { .. } => {
                pane.rejected = Some(Logged {
                    event: record.clone(),
                    verified,
                    published_at,
                });
            }
        }
        debug_assert!(
            record.provider != "claude" || pane.claude.awaits(pane.pending.as_ref()),
            "[I-P] the writer's Pending and the fold's awaiting session diverged at seq {}",
            record.seq
        );
        reclaimed
    }

    fn pin_judgment(&self, p: &Proposal, seen: Observation) -> PinJudgment {
        let pane = self.panes.get(p.tmux_session).filter(|pane| pane.verified);
        let pin = pane.and_then(|pane| pane.current.as_ref());
        let pinned_at = pane.and_then(|pane| pane.pinned_at);
        let session = p.session().or(pin.map(|pin| pin.session_id.as_str()));
        judge_pin(
            pin,
            pinned_at,
            session.unwrap_or_default(),
            Path::new(p.path),
            seen,
        )
    }

    fn renumbered_source(&self, p: &Proposal) -> Result<SourceId, Committed> {
        let opened = observe_transcript(Path::new(p.path));
        #[cfg(test)]
        super::after_check();
        let source = match self.pin_judgment(p, Observation::Opened(opened.as_ref())) {
            PinJudgment::Verified(source) => source,
            PinJudgment::Recheck => return Err(Committed::Recheck),
            _ => return Err(Committed::Anomaly),
        };
        let replaced = !codex::source_file_matches(&source);
        match replaced {
            true => Err(Committed::Recheck),
            false => Ok(source),
        }
    }

    fn reclaims(&self, p: &Proposal) -> bool {
        let pane = self.panes.get(p.tmux_session);
        let (event, published_at) = (
            p.hook.map(|h| h.event.as_str()),
            p.hook.and_then(|h| h.published_at),
        );
        let session = p.session().unwrap_or_default();
        claude_fold::reclaims(p.provider, event, session, published_at, pane)
    }

    fn plan(&mut self, p: &Proposal, mode: Plan) -> Planned {
        let reclaim = matches!(mode, Plan::Reclaim(_));
        if reclaim && !self.reclaims(p) {
            return Planned::Keep(Committed::Unchanged);
        }
        let mode = match mode {
            Plan::Reclaim(source) => Plan::Verified(source),
            mode => mode,
        };
        let stat =
            matches!(mode, Plan::Stat(_)).then(|| stat::path(p.path).map(|m| file_identity(&m)));
        let file = match mode {
            Plan::Stat(_) => stat.as_ref().and_then(|stat| stat.as_ref().ok().copied()),
            Plan::Verified(source) | Plan::Reclaim(source) => Some((source.dev, source.ino)),
            Plan::ForcePending | Plan::Rejected(_) => None,
        };
        if let Plan::Stat(Some(expected)) = mode
            && file != Some((expected.dev, expected.ino))
        {
            return Planned::Keep(Committed::Recheck);
        }
        let seen = match (mode, stat) {
            (Plan::Verified(source), _) => Some(Observation::Checked(source)),
            (_, Some(stat)) => Some(Observation::Stat(stat)),
            _ => None,
        };
        let repin = match seen.map(|seen| self.pin_judgment(p, seen)) {
            Some(PinJudgment::Anomaly) => return Planned::Keep(Committed::Anomaly),
            Some(PinJudgment::Recheck) => return Planned::Keep(Committed::Recheck),
            Some(PinJudgment::Renumbered) => match self.renumbered_source(p) {
                Ok(source) => Some(source),
                Err(committed) => return Planned::Keep(committed),
            },
            _ => None,
        };
        let (mode, file) = match &repin {
            Some(source) => (Plan::Verified(source), Some((source.dev, source.ino))),
            None => (mode, file),
        };
        let pane = self.panes.entry(p.tmux_session.to_owned()).or_default();
        let session = p.session();
        let replaced = p.replaced.filter(|(path, id)| {
            let id = id.map(str::trim).filter(|id| !id.is_empty());
            *path != p.path || id.zip(session).is_some_and(|(a, b)| a != b)
        });
        let replaced = replaced.and_then(|(path, id)| {
            let meta = stat::path(path).ok()?;
            Some(source_id(id, path, file_identity(&meta)))
        });
        let old = pane.current.clone().or(replaced);
        let payload_session_id = session.unwrap_or_default().to_owned();
        let pending = pane.pending.as_ref();
        let pending = pending.filter(|e| pending_matches(e, session, p.path));
        let refresh = matches!(
            p.cause,
            CauseSource::Hook(BindingCause::SameSessionVerified)
        ) && pane.refreshed.as_ref() != pane.current.as_ref();
        let unsettled =
            matches!(mode, Plan::Verified(_)) && (!pane.verified || pending.is_some() || refresh);
        let (new, inherited) = if let Plan::Rejected(reason) = mode {
            let payload_transcript_path = p.payload_path();
            let reason = reason.to_owned();
            let new = BindingTarget::Rejected {
                payload_session_id,
                payload_transcript_path,
                reason,
            };
            (new, None)
        } else if !matches!(mode, Plan::ForcePending)
            && !unsettled
            && !reclaim
            && pane
                .current
                .as_ref()
                .is_some_and(|current| same_source(current, session, p.path, file))
            && !resumes_under_new_execution(p, pane.nonce.as_deref())
        {
            return Planned::Keep(Committed::Unchanged);
        } else {
            match (file, pending) {
                (None, Some(_)) => return Planned::Keep(Committed::Unchanged),
                (None, None) => {
                    let payload_transcript_path = p.payload_path();
                    let new = BindingTarget::Pending {
                        payload_session_id,
                        payload_transcript_path,
                    };
                    (new, None)
                }
                (Some(file), Some(pending)) => {
                    let waited = match &pending.new {
                        BindingTarget::Pending {
                            payload_session_id, ..
                        } => Some(payload_session_id.as_str()),
                        _ => None,
                    };
                    let source = source_id(session.or(waited), p.path, file);
                    let pending_seq = pending.seq;
                    let new = BindingTarget::Resolved {
                        pending_seq,
                        source,
                    };
                    (new, Some(pending.clone()))
                }
                (Some(file), None) => (
                    BindingTarget::Source(source_id(session, p.path, file)),
                    None,
                ),
            }
        };
        let verified = matches!(mode, Plan::Verified(_));
        let repinned = matches!(&new, BindingTarget::Source(s) if pane.current.as_ref() == Some(s));
        let pinned = pane.verified;
        if reclaim && !(repinned && pinned) {
            return Planned::Keep(Committed::Unchanged);
        }
        let rejected = matches!(mode, Plan::Rejected(_)).then_some(());
        let nonce = match observe_spawn_nonce_marker(p.tmux_session) {
            SpawnNonceMarker::Known(nonce) => Some(nonce),
            _ => None,
        };
        let pending_at = inherited
            .as_ref()
            .filter(|e| e.cause == BindingCause::Clear)
            .map(|event| event.evidence.received_at);
        let (cause, parent_hint) = match inherited {
            Some(pending) => (pending.cause, pending.parent_hint),
            None => {
                let cause = match p.cause {
                    CauseSource::Hook(cause) => cause,
                    CauseSource::Observed => BindingCause::Unknown,
                    CauseSource::Launch if nonce.is_none() || pane.nonce == nonce => {
                        BindingCause::Unknown
                    }
                    CauseSource::Launch => {
                        match nonce.as_deref().and_then(|n| launch_mode(p.provider, n)) {
                            Some(mode) if mode == "fresh" => BindingCause::Startup,
                            Some(mode) if mode == "resume" => BindingCause::Resume,
                            _ => BindingCause::Unknown,
                        }
                    }
                };
                let derived = matches!(
                    cause,
                    BindingCause::Fork | BindingCause::Compact | BindingCause::Continuation
                );
                let parent = (derived && rejected.is_none() && !repinned)
                    .then(|| old.clone())
                    .flatten();
                (cause, parent)
            }
        };
        if rejected.is_some()
            && pane.rejected.as_ref().is_some_and(|last| {
                last.event.new == new
                    && last.event.cause == cause
                    && last.event.execution_nonce == nonce
            })
        {
            return Planned::Keep(Committed::Unchanged);
        }
        let hook_event = p.hook.map(|hook| hook.event.clone());
        let received_at =
            pending_at.unwrap_or_else(|| p.hook.map_or_else(Utc::now, |hook| hook.received_at));
        let published_at = p.hook.and_then(|hook| hook.published_at);
        let mut event = BindingEvent {
            seq: self.last_seq + 1,
            channel_id: p.channel_id,
            provider: p.provider.to_owned(),
            tmux_session: p.tmux_session.to_owned(),
            execution_nonce: nonce,
            old,
            new,
            cause,
            parent_hint,
            evidence: BindingEvidence {
                hook_event,
                received_at,
            },
            committed_at: Utc::now(),
        };
        if verified
            && event.evidence.hook_event.as_deref() == Some("user_prompt_submit")
            && pane.follows_clear(&event, published_at)
        {
            event.cause = BindingCause::Clear;
            if let Some(start) = &pane.rejected {
                event.evidence.received_at = start.event.evidence.received_at;
            }
        }
        Planned::Append(Box::new(event), verified, published_at)
    }

    fn append(
        &mut self,
        path: &Path,
        record: &BindingEvent,
        verified: bool,
        published_at: Option<DateTime<Utc>>,
    ) -> io::Result<()> {
        read_cache::invalidate(path);
        let logged = LoggedRef {
            event: record,
            verified,
            published_at,
        };
        let mut line = serde_json::to_vec(&logged).map_err(io::Error::other)?;
        line.push(b'\n');
        let mut file = log_record::open_for_append(path)?;
        let start = file.seek(SeekFrom::End(0))?;
        let parents_synced = self.parents_synced;
        let mut write = || -> io::Result<()> {
            fault("write")?;
            file.write_all(&line)?;
            fault("sync")?;
            file.sync_all()?;
            if !parents_synced {
                fsync_parent_dir(path)?;
                path.parent().map_or(Ok(()), fsync_parent_dir)?;
            }
            Ok(())
        };
        if let Err(error) = write() {
            if file.set_len(start).and_then(|()| file.sync_all()).is_err() {
                self.poisoned = true;
            }
            return Err(error);
        }
        self.parents_synced = true;
        Ok(())
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn forget_channel_for_tests(channel_id: u64) {
    if let Ok(path) = log_path(channel_id) {
        let mut logs = lock_logs();
        logs.remove(&path);
        read_cache::invalidate(&path);
        crate::utils::parsed_bytes::forget(&path);
    }
}

#[cfg(test)]
mod lane_tests;

#[cfg(test)]
mod cache_tests;

#[cfg(all(test, unix))]
mod admission_tests;
