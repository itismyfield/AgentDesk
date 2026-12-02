//! Decides whether a Claude hook, restore or registration names a transcript the pane may bind to.
//! Payload path, session id, opened-file identity and first record decide; mtime never does.
//! A session the pane left comes back only on a hook published after every transition the log knows.

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::services::claude_tui::hook_server::HookEventKind;
use crate::services::cluster::stream_relay::SourceFileIdentity;
use crate::services::tui_prompt_dedupe::binding_events::{HookSignal, SourceId};

mod renumber;
#[cfg(test)]
pub(crate) use renumber::boot_time_for_tests;
use renumber::renumbered;

/// Longest first line read to learn whose transcript a file is.
const FIRST_RECORD_LIMIT: u64 = 1 << 20;

/// Parent-session facts of one Claude hook payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClaudeHookSource {
    pub event: String,
    pub session_id: String,
    pub transcript_path: PathBuf,
    /// SessionStart `source`: startup, resume, clear, compact or fork.
    pub start_source: Option<String>,
    /// When the sender queued the hook; `None` for a hook without relay headers.
    pub published_at: Option<DateTime<Utc>>,
}

impl ClaudeHookSource {
    /// Reads parent fields only, so a subagent's `agent_transcript_path` never names the pane source.
    #[cfg(all(test, unix))]
    pub(crate) fn from_payload(payload: &Value) -> Option<Self> {
        let field = |key: &str| payload.get(key).and_then(Value::as_str);
        Some(Self {
            event: field("hook_event_name")?.to_string(),
            session_id: field("session_id")?.to_string(),
            transcript_path: PathBuf::from(field("transcript_path")?),
            start_source: field("source").map(str::to_string),
            published_at: None,
        })
    }

    /// `transcript_path` is the payload's path, already spelled under the pane's projects root.
    pub(crate) fn from_signal(
        session_id: &str,
        hook: &HookSignal,
        transcript_path: PathBuf,
    ) -> Self {
        Self {
            event: hook.event.clone(),
            session_id: session_id.to_owned(),
            transcript_path,
            start_source: hook.source.clone(),
            published_at: hook.published_at,
        }
    }

    fn is_explicit_resume(&self) -> bool {
        HookEventKind::from_path(&self.event) == HookEventKind::SessionStart
            && self.start_source.as_deref() == Some("resume")
    }

    /// A resume or a prompt: the hooks that may bring the pane back to a session it left.
    fn may_return(&self) -> bool {
        let prompt = HookEventKind::from_path(&self.event) == HookEventKind::UserPromptSubmit;
        self.is_explicit_resume() || prompt
    }
}

/// A pane's Claude sessions in its current execution, as the binding log's records moved it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceHistory {
    pub current: Option<Visit>,
    pub awaiting: Option<Visit>,
    pub left: BTreeMap<String, Left>,
    /// No unreadable line, seq gap, overflow or record without a nonce touched this execution.
    pub complete: bool,
}

/// `since`: publish time of the hook that moved the pane here, if a hook did; `seen`: the record's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Visit {
    pub session: String,
    pub pin: Option<SourceId>,
    /// Commit time of the record that pinned `pin`.
    pub pinned_at: Option<DateTime<Utc>>,
    pub since: Option<DateTime<Utc>>,
    pub seen: DateTime<Utc>,
}

/// A session the pane moved on from: its pin then, and the time of the record that moved it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Left {
    pub pin: Option<SourceId>,
    /// Commit time of the record that pinned `pin`.
    pub pinned_at: Option<DateTime<Utc>>,
    pub left_at: DateTime<Utc>,
}

impl SourceHistory {
    /// Times a hook must be published after to prove a return to `left`: leaving it, and the
    /// moves to the current and waiting sessions.
    fn bounds(&self, left: &Left) -> Vec<DateTime<Utc>> {
        let visits = [&self.current, &self.awaiting].into_iter().flatten();
        let visits = visits.map(|visit| visit.since.unwrap_or(visit.seen));
        std::iter::once(left.left_at).chain(visits).collect()
    }
}

/// A transcript a hook's check verified for the pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClaudeSource {
    pub session_id: String,
    pub path: PathBuf,
    /// None until a hook verified the file; the launch binding exists before it.
    pub file: Option<SourceFileIdentity>,
}

impl ClaudeSource {
    /// The log identity of a verified source; `None` without a Unix file identity.
    pub(crate) fn source_id(&self) -> Option<SourceId> {
        match self.file? {
            #[cfg(unix)]
            SourceFileIdentity::Unix { dev, ino } => Some(SourceId {
                session_id: self.session_id.clone(),
                path: self.path.clone(),
                dev,
                ino,
            }),
            SourceFileIdentity::Unavailable => None,
        }
    }
}

/// First line of an opened transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FirstRecord {
    /// Empty file, or its first line is still being written.
    NotWritten,
    Session(String),
    /// A complete first line that names no session.
    Unnamed,
}

/// What opening the payload's `transcript_path` found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenedTranscript {
    Missing,
    Opened {
        file: SourceFileIdentity,
        first: FirstRecord,
    },
}

/// Opens `path` once and reads its (dev, ino) and first record from that same descriptor.
pub fn observe_transcript(path: &Path) -> io::Result<OpenedTranscript> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(OpenedTranscript::Missing);
        }
        Err(error) => return Err(error),
    };
    let identity = SourceFileIdentity::from_open_file(&file);
    let mut line = Vec::new();
    BufReader::new(file.take(FIRST_RECORD_LIMIT)).read_until(b'\n', &mut line)?;
    let first = if line.last() != Some(&b'\n') {
        FirstRecord::NotWritten
    } else {
        serde_json::from_slice::<Value>(&line)
            .ok()
            .and_then(|record| record.get("sessionId")?.as_str().map(str::to_string))
            .map_or(FirstRecord::Unnamed, FirstRecord::Session)
    };
    Ok(OpenedTranscript::Opened {
        file: identity,
        first,
    })
}

/// One look at a source's transcript: a check's descriptor, a stat, or an identity already checked.
pub enum Observation<'a> {
    /// `observe_transcript`: identity and first record read from one descriptor.
    Opened(Result<&'a OpenedTranscript, &'a io::Error>),
    /// Only the (dev, ino) a stat of the path found; the first record is not read.
    Stat(io::Result<(u64, u64)>),
    /// An identity a check verified from its own first record.
    Checked(&'a SourceId),
}

/// What an observation proves once the pane's pin judges it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PinJudgment {
    /// The pinned file itself, or an unpinned source's first verification: bind this identity.
    Verified(SourceId),
    /// A stat of a source no pin holds: logged as the stat finds it, not verified.
    Unpinned,
    /// No pin and no verified transcript yet: a durable Pending, never acknowledged as bound.
    Pending,
    /// The pinned file could not be read: binding and cursor stay, nothing succeeds, judged again.
    Recheck,
    /// The pinned file was replaced, rewritten or removed: the pin stays and nothing binds over it.
    Anomaly,
    /// A stat found the pinned inode on a device renumbered since an earlier boot; only its first
    /// record can prove it is the pinned file.
    Renumbered,
    /// A complete first record naming another session, or none.
    Foreign,
    /// Its own first record but no file identity to pin.
    Unidentified,
}

/// The one rule every hook, restore and registration of a Claude source goes through: a pin on
/// `session`'s `path` admits only its own file, and without one only a verified first record binds.
/// `pinned_at` is when the pin was committed; a reboot may renumber only an earlier boot's pin.
pub fn judge_pin(
    pin: Option<&SourceId>,
    pinned_at: Option<DateTime<Utc>>,
    session: &str,
    path: &Path,
    seen: Observation,
) -> PinJudgment {
    use PinJudgment::{
        Anomaly, Foreign, Pending, Recheck, Renumbered, Unidentified, Unpinned, Verified,
    };
    let pin = pin.filter(|pin| pin.session_id == session && pin.path == path);
    let pinned_file = pin.map(|pin| (pin.dev, pin.ino));
    let renumbered = |file| pin.is_some_and(|pin| renumbered(pin, pinned_at, file));
    let (file, first) = match seen {
        // A checked identity was proven by its own first record.
        Observation::Checked(source) => {
            let checked = (source.dev, source.ino);
            return match pinned_file {
                Some(file) if file != checked && !renumbered(checked) => Anomaly,
                _ => Verified(source.clone()),
            };
        }
        Observation::Stat(Ok(file)) => {
            return match pin {
                Some(pin) if pinned_file == Some(file) => Verified(pin.clone()),
                Some(_) if renumbered(file) => Renumbered,
                Some(_) => Anomaly,
                None => Unpinned,
            };
        }
        Observation::Stat(Err(error)) if error.kind() == io::ErrorKind::NotFound => {
            return if pin.is_some() { Anomaly } else { Pending };
        }
        Observation::Opened(Ok(OpenedTranscript::Missing)) => {
            return if pin.is_some() { Anomaly } else { Pending };
        }
        Observation::Stat(Err(_)) | Observation::Opened(Err(_)) => {
            return if pin.is_some() { Recheck } else { Pending };
        }
        Observation::Opened(Ok(OpenedTranscript::Opened { file, first })) => (file, first),
    };
    let identity = match file {
        #[cfg(unix)]
        SourceFileIdentity::Unix { dev, ino } => Some((*dev, *ino)),
        SourceFileIdentity::Unavailable => None,
    };
    let own = matches!(first, FirstRecord::Session(id) if id == session);
    let renumbered_own = own;
    match (pin, identity) {
        // A file rewritten or truncated in place keeps its inode, so its first record decides too.
        (Some(pin), Some(file)) if own && pinned_file == Some(file) => Verified(pin.clone()),
        (Some(pin), Some(file)) if renumbered_own && renumbered(file) => {
            Verified(renumber::under_new_device(pin, file))
        }
        (Some(_), _) => Anomaly,
        (None, _) if *first == FirstRecord::NotWritten => Pending,
        (None, _) if !own => Foreign,
        (None, None) => Unidentified,
        (None, Some((dev, ino))) => Verified(SourceId {
            session_id: session.to_owned(),
            path: path.to_path_buf(),
            dev,
            ino,
        }),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SourceVerdict {
    /// The hook is about the bound source; same path, (dev, ino) and first record.
    Current,
    /// The bound session's file is now verified; record this identity for it.
    Confirm(ClaudeSource),
    /// A newly verified source takes over from the bound one.
    Rotate(ClaudeSource),
    /// Path and id agree, but the file or its first record does not exist yet, or it is unreadable.
    Pending,
    /// The bound source's pinned file could not be read; the pane keeps its binding meanwhile.
    Recheck,
    /// A resume or prompt naming a session the pane left, with no publish time, complete history or
    /// known binding to prove it came after the pane's last transition: nothing is bound.
    PendingConflict,
    Rejected(SourceRejection),
    /// The bound source's file was replaced or removed; stop instead of rebinding.
    Anomaly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceRejection {
    InvalidSessionId,
    /// The path is not `<projects root>/<project>/<session_id>.jsonl`.
    NotTopLevelTranscript,
    /// The file's first record names another session, or none.
    FirstRecordMismatch,
    IdentityUnavailable,
    /// The session is one the pane already left.
    Regression,
    /// A start Claude may run after it moved on, so it cannot show it is newer than a hooked move;
    /// a later hook of its session adopts it.
    UnprovenStart,
    /// The transcript records a headless SDK entrypoint, or its entrypoint could not be read.
    NotTuiTranscript,
}

/// Judges one hook against the bound session, its pin and the pane's history: a left session needs
/// a proven return, and a hook published before a transition the pane made is refused.
pub(crate) fn verify_claude_source(
    hook: &ClaudeHookSource,
    projects_root: &Path,
    opened: Result<&OpenedTranscript, &io::Error>,
    bound: &str,
    (pin, pinned_at): (Option<&SourceId>, Option<DateTime<Utc>>),
    history: &SourceHistory,
) -> SourceVerdict {
    use SourceVerdict::{Anomaly, PendingConflict, Rejected};
    if let Some(rejection) = precheck(hook, projects_root) {
        return Rejected(rejection);
    }
    let seen = Observation::Opened(opened);
    let (session, published) = (hook.session_id.as_str(), hook.published_at);
    if session == bound {
        // The bound session named at another path is not the file its pin holds.
        if pin.is_some_and(|pin| pin.path != hook.transcript_path) {
            return Anomaly;
        }
        return judged((pin, pinned_at), hook, seen, true);
    }
    if let Some(left) = history.left.get(session) {
        let older = published.is_some_and(|t| history.bounds(left).iter().any(|b| t <= *b));
        if older || !hook.may_return() {
            return Rejected(SourceRejection::Regression);
        }
        let known = (history.current.as_ref()).is_some_and(|current| current.session == bound);
        let proven = published.is_some() && history.complete && known;
        if !proven {
            return PendingConflict;
        }
        let pinned_at = left.pinned_at;
        return judged((left.pin.as_ref(), pinned_at), hook, seen, false);
    }
    let awaited = (history.awaiting.as_ref()).is_some_and(|waiting| waiting.session == session);
    let moved = [&history.current, &history.awaiting].into_iter().flatten();
    let since: Vec<_> = moved
        .filter(|v| v.session != session)
        .filter_map(|v| v.since)
        .collect();
    let stale = published.is_some_and(|t| since.iter().any(|since| t < *since));
    if !awaited && stale {
        return Rejected(SourceRejection::Regression);
    }
    // A start Claude may run after it moved on cannot prove it is newer than a hooked move.
    // An in-session resume holds Claude's next input until its hooks end, so its start is a move.
    let start = HookEventKind::from_path(&hook.event) == HookEventKind::SessionStart;
    let background = start && matches!(hook.start_source.as_deref(), Some("startup" | "clear"));
    match judged((None, None), hook, seen, false) {
        SourceVerdict::Rotate(_)
            if !awaited && background && published.is_some() && !since.is_empty() =>
        {
            // Refused, not Pending: a Pending would be resolved by its own retry once awaited.
            Rejected(SourceRejection::UnprovenStart)
        }
        verdict => verdict,
    }
}

/// What `pin`, the bound session's or the one a left session had, makes of the hook's file.
fn judged(
    (pin, pinned_at): (Option<&SourceId>, Option<DateTime<Utc>>),
    hook: &ClaudeHookSource,
    seen: Observation,
    bound: bool,
) -> SourceVerdict {
    use SourceVerdict::{Anomaly, Confirm, Current, Pending, Recheck, Rejected, Rotate};
    match judge_pin(
        pin,
        pinned_at,
        &hook.session_id,
        &hook.transcript_path,
        seen,
    ) {
        PinJudgment::Verified(id) if bound && pin == Some(&id) => Current,
        PinJudgment::Verified(id) => {
            #[cfg(unix)]
            let file = SourceFileIdentity::Unix {
                dev: id.dev,
                ino: id.ino,
            };
            #[cfg(not(unix))]
            let file = SourceFileIdentity::Unavailable;
            let source = ClaudeSource {
                session_id: id.session_id,
                path: id.path,
                file: Some(file),
            };
            if bound {
                Confirm(source)
            } else {
                Rotate(source)
            }
        }
        PinJudgment::Pending | PinJudgment::Unpinned => Pending,
        // An opened file is judged by its first record, so a stat-only renumber never comes here.
        PinJudgment::Recheck | PinJudgment::Renumbered => Recheck,
        PinJudgment::Anomaly => Anomaly,
        PinJudgment::Foreign => Rejected(SourceRejection::FirstRecordMismatch),
        PinJudgment::Unidentified => Rejected(SourceRejection::IdentityUnavailable),
    }
}

/// The checks that need no file: a valid session id and a top-level transcript path.
pub(crate) fn precheck(hook: &ClaudeHookSource, projects_root: &Path) -> Option<SourceRejection> {
    if uuid::Uuid::parse_str(&hook.session_id).is_err() {
        return Some(SourceRejection::InvalidSessionId);
    }
    if !is_top_level_transcript(projects_root, &hook.transcript_path, &hook.session_id) {
        return Some(SourceRejection::NotTopLevelTranscript);
    }
    None
}

/// Spells `payload` under `root` when only the spelling differs (a symlinked or `/private` root);
/// any other path is returned as is and fails the top-level check.
pub(crate) fn normalize_payload_path(root: &Path, payload: &Path) -> PathBuf {
    if payload.starts_with(root) {
        return payload.to_path_buf();
    }
    let parts = payload.parent().and_then(|project| {
        let same_root =
            std::fs::canonicalize(project.parent()?).ok()? == std::fs::canonicalize(root).ok()?;
        same_root.then(|| (project.file_name(), payload.file_name()))
    });
    match parts {
        Some((Some(project), Some(file))) => root.join(project).join(file),
        _ => payload.to_path_buf(),
    }
}

pub fn is_top_level_transcript(root: &Path, path: &Path, session_id: &str) -> bool {
    let file_name = format!("{session_id}.jsonl");
    let Ok(rest) = path.strip_prefix(root) else {
        return false;
    };
    let parts: Vec<Component<'_>> = rest.components().collect();
    path.is_absolute()
        && matches!(parts.as_slice(), [Component::Normal(_), Component::Normal(name)]
            if *name == OsStr::new(&file_name))
}

/// Byte offset where a fork's own rows start, and how many leading rows it inherited.
#[allow(dead_code)] // Dormant until the fork boundary path calls it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ForkBoundary {
    pub offset: u64,
    pub inherited_rows: usize,
}

/// Why a fork boundary cannot be named; the caller stops that source instead of guessing.
#[allow(dead_code)] // Dormant until the fork boundary path calls it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ForkBoundaryError {
    ParentUuidsUnknown,
    UnreadableRow,
    NoInheritedRows,
    MixedRows,
    EofBeforeNewRow,
}

/// Finds the byte after the leading rows whose `uuid` the parent already had.
/// Rows are matched by native uuid only; bodies are never compared.
#[allow(dead_code)] // Dormant until the fork boundary path calls it.
pub(crate) fn fork_start_boundary(
    parent_uuids: &HashSet<String>,
    fork_head: &[u8],
) -> Result<ForkBoundary, ForkBoundaryError> {
    if parent_uuids.is_empty() {
        return Err(ForkBoundaryError::ParentUuidsUnknown);
    }
    let (mut read, mut offset, mut inherited, mut seen_new) = (0u64, 0u64, 0usize, false);
    for line in fork_head.split_inclusive(|byte| *byte == b'\n') {
        if line.last() != Some(&b'\n') {
            break;
        }
        read += line.len() as u64;
        let record: Value =
            serde_json::from_slice(line).map_err(|_| ForkBoundaryError::UnreadableRow)?;
        let Some(uuid) = record.get("uuid").and_then(Value::as_str) else {
            continue;
        };
        match (parent_uuids.contains(uuid), seen_new) {
            (true, true) => return Err(ForkBoundaryError::MixedRows),
            (true, false) => (inherited, offset) = (inherited + 1, read),
            (false, _) if inherited == 0 => return Err(ForkBoundaryError::NoInheritedRows),
            (false, _) => seen_new = true,
        }
    }
    if !seen_new {
        return Err(ForkBoundaryError::EofBeforeNewRow);
    }
    Ok(ForkBoundary {
        offset,
        inherited_rows: inherited,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::{Duration, SystemTime};

    use serde_json::json;

    use super::*;

    const A: &str = "0a000000-0000-4000-8000-00000000000a";
    const B: &str = "0b000000-0000-4000-8000-00000000000b";
    const C: &str = "0c000000-0000-4000-8000-00000000000c";
    const D: &str = "0d000000-0000-4000-8000-00000000000d";

    fn transcript(root: &Path, session: &str) -> PathBuf {
        root.join("-work-tree").join(format!("{session}.jsonl"))
    }

    fn first_row(session: &str) -> String {
        format!("{}\n", json!({"type": "mode", "sessionId": session}))
    }

    fn write(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn hook(event: &str, session: &str, path: &Path, source: Option<&str>) -> ClaudeHookSource {
        let payload = json!({"hook_event_name": event, "session_id": session,
            "transcript_path": path, "source": source});
        ClaudeHookSource::from_payload(&payload).unwrap()
    }

    /// Judges `hook` with the last source bound and the earlier ones left, at no known time.
    fn verify(
        hook: &ClaudeHookSource,
        root: &Path,
        opened: Result<&OpenedTranscript, &io::Error>,
        history: &[ClaudeSource],
    ) -> SourceVerdict {
        let (bound, rest) = history
            .split_last()
            .map_or((None, &[][..]), |(b, r)| (Some(b), r));
        let left_at = DateTime::<Utc>::UNIX_EPOCH;
        let left = rest.iter().map(|source| {
            let pin = source.source_id();
            let pinned_at = None;
            (
                source.session_id.clone(),
                Left {
                    pin,
                    pinned_at,
                    left_at,
                },
            )
        });
        let history = SourceHistory {
            left: left.collect(),
            ..SourceHistory::default()
        };
        let pin = bound.and_then(ClaudeSource::source_id);
        let bound = bound.map_or("", |bound| bound.session_id.as_str());
        verify_claude_source(hook, root, opened, bound, (pin.as_ref(), None), &history)
    }

    /// Opens the payload's file and applies the verdict to the history as the binding would.
    fn feed(
        root: &Path,
        history: &mut Vec<ClaudeSource>,
        hook: &ClaudeHookSource,
    ) -> SourceVerdict {
        let opened = observe_transcript(&hook.transcript_path).unwrap();
        let verdict = verify(hook, root, Ok(&opened), history);
        match &verdict {
            SourceVerdict::Confirm(source) => *history.last_mut().unwrap() = source.clone(),
            SourceVerdict::Rotate(source) => history.push(source.clone()),
            _ => {}
        }
        verdict
    }

    fn kind(verdict: &SourceVerdict) -> &'static str {
        match verdict {
            SourceVerdict::Current => "current",
            SourceVerdict::Confirm(_) => "confirm",
            SourceVerdict::Rotate(_) => "rotate",
            SourceVerdict::Pending => "pending",
            SourceVerdict::Recheck => "recheck",
            SourceVerdict::PendingConflict => "conflict",
            SourceVerdict::Rejected(_) => "rejected",
            SourceVerdict::Anomaly => "anomaly",
        }
    }

    fn bound_chain(root: &Path, sessions: &[&str]) -> Vec<ClaudeSource> {
        let mut history = Vec::new();
        for session in sessions {
            let path = transcript(root, session);
            write(&path, &first_row(session));
            let verdict = feed(
                root,
                &mut history,
                &hook("UserPromptSubmit", session, &path, None),
            );
            assert!(matches!(verdict, SourceVerdict::Rotate(_)), "{verdict:?}");
        }
        history
    }

    #[test]
    fn a_late_hook_from_a_left_session_never_rebinds_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut history = bound_chain(root, &[A, B, C]);
        let rejected = SourceVerdict::Rejected(SourceRejection::Regression);
        assert_eq!(
            feed(
                root,
                &mut history,
                &hook("Stop", B, &transcript(root, B), None)
            ),
            rejected
        );
        let end = hook("SessionEnd", A, &transcript(root, A), None);
        assert_eq!(feed(root, &mut history, &end), rejected);
        // An explicit resume back to B looks the same as a late B start, so it waits for more evidence.
        let resume = hook("SessionStart", B, &transcript(root, B), Some("resume"));
        assert_eq!(
            feed(root, &mut history, &resume),
            SourceVerdict::PendingConflict
        );
        assert_eq!(history.len(), 3);
        let stop = hook("Stop", C, &transcript(root, C), None);
        assert_eq!(feed(root, &mut history, &stop), SourceVerdict::Current);
    }

    #[test]
    fn snake_case_session_start_is_an_explicit_resume() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let history = bound_chain(root, &[A, B, C]);
        // The receiver hands hooks over under their snake_case event name.
        let signal = HookSignal::from_payload("session_start", &json!({"source": "resume"}));
        let resume = ClaudeHookSource::from_signal(B, &signal, transcript(root, B));
        let opened = observe_transcript(&resume.transcript_path).unwrap();
        assert_eq!(
            verify(&resume, root, Ok(&opened), &history),
            SourceVerdict::PendingConflict
        );
    }

}
