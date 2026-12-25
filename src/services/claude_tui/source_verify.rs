use std::collections::BTreeMap;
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
pub(crate) use renumber::{before_boot, renumbered_file};

const FIRST_RECORD_LIMIT: u64 = 1 << 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClaudeHookSource {
    pub event: String,
    pub session_id: String,
    pub transcript_path: PathBuf,
    pub start_source: Option<String>,
    pub published_at: Option<DateTime<Utc>>,
}

impl ClaudeHookSource {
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

    fn may_return(&self) -> bool {
        let prompt = HookEventKind::from_path(&self.event) == HookEventKind::UserPromptSubmit;
        self.is_explicit_resume() || prompt
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceHistory {
    pub current: Option<Visit>,
    pub awaiting: Option<Visit>,
    pub left: BTreeMap<String, Left>,
    pub complete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Visit {
    pub session: String,
    pub pin: Option<SourceId>,
    pub pinned_at: Option<DateTime<Utc>>,
    pub since: Option<DateTime<Utc>>,
    pub seen: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Left {
    pub pin: Option<SourceId>,
    pub pinned_at: Option<DateTime<Utc>>,
    pub left_at: DateTime<Utc>,
}

impl SourceHistory {
    fn bounds(&self, left: &Left) -> Vec<DateTime<Utc>> {
        let visits = [&self.current, &self.awaiting].into_iter().flatten();
        let visits = visits.map(|visit| visit.since.unwrap_or(visit.seen));
        std::iter::once(left.left_at).chain(visits).collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClaudeSource {
    pub session_id: String,
    pub path: PathBuf,
    pub file: Option<SourceFileIdentity>,
}

impl ClaudeSource {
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FirstRecord {
    NotWritten,
    Session(String),
    Unnamed,
}

impl FirstRecord {
    pub(crate) fn complete(line: &[u8]) -> Self {
        if line.len() as u64 >= FIRST_RECORD_LIMIT {
            return Self::NotWritten;
        }
        serde_json::from_slice::<Value>(line)
            .ok()
            .and_then(|record| record.get("sessionId")?.as_str().map(str::to_string))
            .map_or(Self::Unnamed, Self::Session)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenedTranscript {
    Missing,
    Opened {
        file: SourceFileIdentity,
        first: FirstRecord,
    },
}

pub fn observe_transcript(path: &Path) -> io::Result<OpenedTranscript> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(OpenedTranscript::Missing);
        }
        Err(error) => return Err(error),
    };
    observe_open_transcript(&file)
}

pub fn observe_open_transcript(file: &File) -> io::Result<OpenedTranscript> {
    let identity = SourceFileIdentity::from_open_file(file);
    let mut line = Vec::new();
    BufReader::new(file.take(FIRST_RECORD_LIMIT)).read_until(b'\n', &mut line)?;
    let first = line
        .strip_suffix(b"\n")
        .map_or(FirstRecord::NotWritten, FirstRecord::complete);
    Ok(OpenedTranscript::Opened {
        file: identity,
        first,
    })
}

pub enum Observation<'a> {
    Opened(Result<&'a OpenedTranscript, &'a io::Error>),
    Stat(io::Result<(u64, u64)>),
    Checked(&'a SourceId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PinJudgment {
    Verified(SourceId),
    Unpinned,
    Pending,
    Recheck,
    Anomaly,
    Renumbered,
    Foreign,
    Unidentified,
}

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
    Current,
    Confirm(ClaudeSource),
    Rotate(ClaudeSource),
    Pending,
    Recheck,
    PendingConflict,
    Rejected(SourceRejection),
    Anomaly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceRejection {
    InvalidSessionId,
    NotTopLevelTranscript,
    FirstRecordMismatch,
    IdentityUnavailable,
    Regression,
    UnprovenStart,
    NotTuiTranscript,
}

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
    let start = HookEventKind::from_path(&hook.event) == HookEventKind::SessionStart;
    let background = start && matches!(hook.start_source.as_deref(), Some("startup" | "clear"));
    match judged((None, None), hook, seen, false) {
        SourceVerdict::Rotate(_)
            if !awaited && background && published.is_some() && !since.is_empty() =>
        {
            Rejected(SourceRejection::UnprovenStart)
        }
        verdict => verdict,
    }
}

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
        PinJudgment::Recheck | PinJudgment::Renumbered => Recheck,
        PinJudgment::Anomaly => Anomaly,
        PinJudgment::Foreign => Rejected(SourceRejection::FirstRecordMismatch),
        PinJudgment::Unidentified => Rejected(SourceRejection::IdentityUnavailable),
    }
}

pub(crate) fn precheck(hook: &ClaudeHookSource, projects_root: &Path) -> Option<SourceRejection> {
    if uuid::Uuid::parse_str(&hook.session_id).is_err() {
        return Some(SourceRejection::InvalidSessionId);
    }
    if !is_top_level_transcript(projects_root, &hook.transcript_path, &hook.session_id) {
        return Some(SourceRejection::NotTopLevelTranscript);
    }
    None
}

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

#[cfg(all(test, unix))]
mod tests {
    use std::collections::HashSet;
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
    fn captured_hooks_bind_only_once_payload_and_opened_file_agree() {
        let fixture: Value = serde_json::from_str(
            &std::fs::read_to_string(
                Path::new(crate::runtime_layout::REPO_ROOT)
                    .join("tests/fixtures/hook_payload/claude-2.1.283.json"),
            )
            .unwrap(),
        )
        .unwrap();
        let shapes = Path::new(crate::runtime_layout::REPO_ROOT)
            .join("tests/fixtures/hook_payload/claude-2.1.283.transcript-first-records.jsonl");
        let first_records: std::collections::HashMap<String, String> =
            std::fs::read_to_string(shapes)
                .unwrap()
                .lines()
                .map(|line| {
                    let record = serde_json::from_str::<Value>(line).unwrap()["record"].clone();
                    let session = record["sessionId"].as_str().unwrap().to_owned();
                    (session, format!("{record}\n"))
                })
                .collect();
        let (mut replayed, mut synthetic) = (HashSet::new(), HashSet::new());
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("projects");
        let rebase = |captured: &Value| {
            let path = Path::new(captured.as_str().unwrap());
            home.path()
                .join(path.strip_prefix(path.ancestors().nth(3).unwrap()).unwrap())
        };
        let tui = "tui_startup_clear_compact_exit";
        let expected = [
            ("print_startup", "pending pending confirm current"),
            ("print_resume", "confirm current current current"),
            (
                tui,
                "pending pending confirm current pending rotate current current current current current current",
            ),
            ("print_fork", "pending pending rotate current"),
        ];
        for (run, want) in expected {
            let events = fixture["runs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["name"] == run);
            let events = events.unwrap()["events"].as_array().unwrap();
            let launch = events[0]["command_session_id"].as_str().unwrap();
            let launch_path = rebase(&events[0]["payload"]["transcript_path"]);
            let mut history = vec![ClaudeSource {
                session_id: launch.to_string(),
                path: launch_path.with_file_name(format!("{launch}.jsonl")),
                file: None,
            }];
            let mut got = Vec::new();
            let mut hooks = Vec::new();
            for event in events {
                let mut payload = event["payload"].clone();
                let path = rebase(&payload["transcript_path"]);
                let session = payload["session_id"].as_str().unwrap().to_string();
                if event["transcript_exists_at_hook"] == true && !path.exists() {
                    let captured = first_records.get(&session);
                    match captured {
                        Some(_) => replayed.insert(session.clone()),
                        None => synthetic.insert(session.clone()),
                    };
                    write(&path, captured.map_or(&first_row(&session), |line| line));
                }
                payload["transcript_path"] = json!(path);
                let parsed = ClaudeHookSource::from_payload(&payload).unwrap();
                got.push(kind(&feed(&root, &mut history, &parsed)));
                hooks.push((event, parsed));
            }
            assert_eq!(got.join(" "), want, "{run}");
            if run != tui {
                continue;
            }
            let (_, late) = hooks
                .iter()
                .find(|(event, _)| event["payload"]["reason"] == "clear")
                .unwrap();
            assert_eq!(
                feed(&root, &mut history, late),
                SourceVerdict::Rejected(SourceRejection::Regression)
            );
            let (stop, parsed) = hooks
                .iter()
                .find(|(event, _)| event["event"] == "SubagentStop")
                .unwrap();
            let child = rebase(&stop["payload"]["agent_transcript_path"]);
            write(&child, &first_row(&parsed.session_id));
            let mut as_parent = parsed.clone();
            as_parent.transcript_path = child;
            assert_eq!(
                feed(&root, &mut history, &as_parent),
                SourceVerdict::Rejected(SourceRejection::NotTopLevelTranscript)
            );
            assert_eq!(history.last().unwrap().path, parsed.transcript_path);
        }
        let runs = fixture["runs"].as_array().unwrap();
        let tui_events = runs.iter().find(|run| run["name"] == tui).unwrap()["events"].clone();
        let clear_target = tui_events.as_array().unwrap().iter().find(|event| {
            event["event"] == "SessionStart" && event["payload"]["source"] == "clear"
        });
        let clear_target = clear_target.unwrap()["payload"]["session_id"]
            .as_str()
            .unwrap();
        assert_eq!(synthetic, HashSet::from([clear_target.to_owned()]));
        let captured: HashSet<String> = first_records.keys().cloned().collect();
        assert_eq!(replayed, captured, "every captured first line replayed");
        assert_eq!(
            replayed.len(),
            3,
            "the three captured runs' own transcripts"
        );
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
        for event in ["SessionStart", "session_start"] {
            let resume = if event == "session_start" {
                let signal = HookSignal::from_payload(event, &json!({"source": "resume"}));
                ClaudeHookSource::from_signal(B, &signal, transcript(root, B))
            } else {
                hook(event, B, &transcript(root, B), Some("resume"))
            };
            assert_eq!(
                feed(root, &mut history, &resume),
                SourceVerdict::PendingConflict,
                "{event}"
            );
        }
        assert_eq!(history.len(), 3);
        let stop = hook("Stop", C, &transcript(root, C), None);
        assert_eq!(feed(root, &mut history, &stop), SourceVerdict::Current);
    }

    #[test]
    fn a_newer_mtime_alone_never_binds_a_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut history = bound_chain(root, &[B, C]);
        let touch = |path: &Path| {
            let later = SystemTime::now() + Duration::from_secs(3600);
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(later)
                .unwrap();
        };
        touch(&transcript(root, B));
        let late = hook("Stop", B, &transcript(root, B), None);
        assert_eq!(
            feed(root, &mut history, &late),
            SourceVerdict::Rejected(SourceRejection::Regression)
        );
        let foreign = transcript(root, D);
        write(&foreign, &first_row(A));
        touch(&foreign);
        assert_eq!(
            feed(root, &mut history, &hook("Stop", D, &foreign, None)),
            SourceVerdict::Rejected(SourceRejection::FirstRecordMismatch)
        );
        let bound = transcript(root, C);
        let stop = hook("Stop", C, &bound, None);
        let pinned = history.last().unwrap().file;
        for (body, first) in [
            (first_row(A), FirstRecord::Session(A.to_string())),
            (String::new(), FirstRecord::NotWritten),
        ] {
            std::fs::write(&bound, &body).unwrap();
            let opened = observe_transcript(&bound).unwrap();
            assert_eq!(
                opened,
                OpenedTranscript::Opened {
                    file: pinned.unwrap(),
                    first
                }
            );
            assert_eq!(feed(root, &mut history, &stop), SourceVerdict::Anomaly);
        }
        let replacement = bound.with_extension("tmp");
        write(&replacement, &first_row(C));
        touch(&replacement);
        std::fs::rename(&replacement, &bound).unwrap();
        assert_eq!(feed(root, &mut history, &stop), SourceVerdict::Anomaly);
        assert_eq!(
            history
                .iter()
                .map(|source| source.session_id.as_str())
                .collect::<Vec<_>>(),
            [B, C]
        );
    }

    #[test]
    fn a_session_start_before_its_transcript_is_written_waits() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut history = bound_chain(root, &[A]);
        let path = transcript(root, B);
        let start = hook("SessionStart", B, &path, Some("clear"));
        assert_eq!(feed(root, &mut history, &start), SourceVerdict::Pending);
        let row = first_row(B);
        write(&path, row.trim_end());
        let submit = hook("UserPromptSubmit", B, &path, None);
        assert_eq!(feed(root, &mut history, &submit), SourceVerdict::Pending);
        write(&path, &row);
        assert!(
            matches!(feed(root, &mut history, &submit), SourceVerdict::Rotate(source) if source.session_id == B)
        );
        assert_eq!(history.len(), 2);
    }
}
