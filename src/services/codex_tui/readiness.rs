//! Whether a Codex pane takes an input, judged from the bound rollout's latest turn since this
//! execution's floor, that turn's Stop and UserPromptSubmit hooks, and the provider process.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::busy_inject::{NativeEnd, read_latest_turn};
use crate::domain::host_observation::HostLiveness;
use crate::services::claude_tui::activity::processes::Descendants;
use crate::services::claude_tui::hook_server::HookEventKind;
use crate::services::tui_prompt_dedupe::binding_context::{self as context, BindingContext};

/// UserPromptSubmit evidence with no readable turn start expires once the rollout has been this
/// quiet and the provider process has no child.
const QUIET: Duration =
    Duration::from_secs(crate::services::tui_turn_state::STALE_USER_SUBMITTED_RECLAIM_SECS as u64);
const EVIDENCE_TTL: chrono::Duration = chrono::Duration::hours(24);
const APPROVAL_TITLE_LAG: chrono::Duration = chrono::Duration::seconds(2);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The process is alive and the latest turn of this execution is proven ended.
    Idle(Proof),
    Busy(Busy),
    /// Nothing proves an end; never read as ready.
    Unknown(Why),
    /// The provider process is gone.
    Gone,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Busy {
    /// The latest turn is open and no valid Stop hook names it.
    OpenTurn(Option<String>),
    /// A UserPromptSubmit hook names a turn whose start the rollout does not show yet.
    PromptSubmitted(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    ProbeError,
    NoRollout,
    SourceArchived,
    Unreadable,
    NoTurn,
}

/// What an Idle judgment stood on: the execution, the rollout file and the turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proof {
    key: Key,
    file: (u64, u64),
    turn: Option<String>,
}

/// One execution's rollout: evidence of another execution or another file never applies.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    nonce: Option<String>,
    path: PathBuf,
}

#[derive(Clone, Debug, Default)]
struct Evidence {
    stop: Option<(String, DateTime<Utc>)>,
    prompt: Option<(String, DateTime<Utc>)>,
    permission: Option<(String, DateTime<Utc>)>,
}

static EVIDENCE: LazyLock<Mutex<HashMap<Key, Evidence>>> = LazyLock::new(Default::default);

fn evidence() -> std::sync::MutexGuard<'static, HashMap<Key, Evidence>> {
    EVIDENCE.lock().unwrap_or_else(|poison| poison.into_inner())
}

pub(crate) fn note_hook(
    accepted: bool,
    provider: &str,
    kind: &HookEventKind,
    payload: &Value,
    context: Option<&BindingContext>,
    published: Option<DateTime<Utc>>,
) {
    let kept = matches!(
        kind,
        HookEventKind::Stop | HookEventKind::UserPromptSubmit | HookEventKind::PermissionRequest
    );
    if !accepted || provider != "codex" || !kept {
        return;
    }
    let (Some(ctx), Some(at)) = (context, published) else {
        return;
    };
    if ctx.provider != "codex"
        || at > Utc::now()
        || at < ctx.created_at
        || !context::execution_context("codex", &ctx.execution_nonce)
            .is_ok_and(|canonical| canonical == *ctx)
    {
        return;
    }
    let turn = crate::services::agent_protocol::codex_payload_turn_id(payload);
    let path = payload["transcript_path"].as_str().map(PathBuf::from);
    let (Some(turn), Some(path)) = (turn, path) else {
        return;
    };
    record(
        Key::new(Some(ctx.execution_nonce.clone()), path),
        kind,
        turn,
        at,
    );
}

impl Key {
    fn new(nonce: Option<String>, path: PathBuf) -> Self {
        Self {
            nonce,
            path: path.canonicalize().unwrap_or(path),
        }
    }
}

pub fn stop_hook_matches(
    path: &Path,
    nonce: &str,
    turn: &str,
    activity: Option<DateTime<Utc>>,
) -> bool {
    let key = Key::new(Some(nonce.to_owned()), path.to_path_buf());
    let state = evidence();
    state
        .get(&key)
        .is_some_and(|known| stop_matches(known, turn, activity))
}

pub fn permission_asked(path: &Path, nonce: &str) -> bool {
    let key = Key::new(Some(nonce.to_owned()), path.to_path_buf());
    let state = evidence();
    state
        .get(&key)
        .and_then(|known| known.permission.as_ref())
        .is_some_and(|(_, seen)| Utc::now().signed_duration_since(*seen) < APPROVAL_TITLE_LAG)
}

fn stop_matches(known: &Evidence, turn: &str, activity: Option<DateTime<Utc>>) -> bool {
    known.stop.as_ref().is_some_and(|(stopped, seen)| {
        stopped == turn && activity.is_none_or(|activity| activity <= *seen)
    })
}

#[cfg(any(test, feature = "test-support"))]
pub fn stop_hook_for_tests(path: &Path, nonce: &str, turn: &str, at: DateTime<Utc>) {
    record(
        Key::new(Some(nonce.to_owned()), path.to_path_buf()),
        &HookEventKind::Stop,
        turn,
        at,
    );
}

fn record(key: Key, kind: &HookEventKind, turn: &str, at: DateTime<Utc>) {
    let mut state = evidence();
    state.retain(|_, entry| {
        [&entry.stop, &entry.prompt, &entry.permission]
            .into_iter()
            .flatten()
            .any(|(_, seen)| at.signed_duration_since(*seen) < EVIDENCE_TTL)
    });
    let entry = state.entry(key).or_default();
    let slot = match kind {
        HookEventKind::Stop => &mut entry.stop,
        HookEventKind::PermissionRequest => &mut entry.permission,
        _ => &mut entry.prompt,
    };
    // A late hook of an older turn never replaces a newer one.
    if slot.as_ref().is_none_or(|(_, seen)| *seen <= at) {
        *slot = Some((turn.to_string(), at));
    }
}

/// What one judgment reads of a pane besides its rollout.
pub struct Pane<'a> {
    pub liveness: HostLiveness,
    /// The pane's execution nonce and the time its launch context was created.
    pub nonce: Option<String>,
    pub floor: Option<DateTime<Utc>>,
    /// The bound rollout.
    pub source: PathBuf,
    pub children: &'a dyn Fn() -> Descendants,
}

fn parse(at: Option<&str>) -> Option<DateTime<Utc>> {
    at?.parse::<DateTime<Utc>>().ok()
}

#[cfg(unix)]
fn identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn identity(path: &Path) -> Option<(u64, u64)> {
    std::fs::metadata(path).ok().map(|meta| (0, meta.len()))
}

fn archived(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".zst");
    PathBuf::from(name)
}

/// The rollout, or its archive, has not changed for the quiet window. With neither file the
/// evidence's own age stands in, so evidence of a vanished rollout cannot hold for good.
fn quiet(path: &Path, seen: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    let stamp = [path.to_path_buf(), archived(path)]
        .iter()
        .find_map(|file| std::fs::metadata(file).ok()?.modified().ok());
    match stamp {
        Some(modified) => SystemTime::now()
            .duration_since(modified)
            .is_ok_and(|age| age >= QUIET),
        None => now
            .signed_duration_since(seen)
            .to_std()
            .is_ok_and(|age| age >= QUIET),
    }
}

/// The judgment itself; every read of the world arrives through `pane`.
pub fn decide(pane: Pane<'_>, now: DateTime<Utc>) -> Verdict {
    match pane.liveness {
        HostLiveness::Live => {}
        HostLiveness::DeadOrAbsent => return Verdict::Gone,
        HostLiveness::ProbeError => return Verdict::Unknown(Why::ProbeError),
    }
    let key = Key::new(pane.nonce, pane.source);
    let file = identity(&key.path);
    let read = file.and_then(|_| read_latest_turn(&key.path));
    // A turn that started before this execution's launch context belongs to an earlier one.
    let earlier = read.as_ref().is_some_and(|read| {
        matches!((pane.floor, parse(read.started_at.as_deref())),
            (Some(floor), Some(started)) if started < floor)
    });
    let (end, turn, started, activity) = match &read {
        Some(read) if !earlier => (
            read.end,
            read.turn.clone(),
            parse(read.started_at.as_deref()),
            parse(read.activity_at.as_deref()),
        ),
        _ => (NativeEnd::NoStart, None, None, None),
    };
    let known = evidence().get(&key).cloned().unwrap_or_default();
    if let Some((submitted, seen)) = &known.prompt {
        let shown = turn.as_deref() == Some(submitted.as_str())
            || started.is_some_and(|started| started > *seen)
            || known
                .stop
                .as_ref()
                .is_some_and(|(stopped, _)| stopped == submitted);
        if shown || (quiet(&key.path, *seen, now) && (pane.children)() == Descendants::NoneObserved)
        {
            if let Some(entry) = evidence().get_mut(&key)
                && entry.prompt.as_ref() == Some(&(submitted.clone(), *seen))
            {
                entry.prompt = None;
            }
        } else {
            return Verdict::Busy(Busy::PromptSubmitted(submitted.clone()));
        }
    }
    let Some(file) = file else {
        return Verdict::Unknown(if archived(&key.path).is_file() {
            Why::SourceArchived
        } else {
            Why::NoRollout
        });
    };
    if read.is_none() {
        return Verdict::Unknown(Why::Unreadable);
    }
    // A Stop hook ends the turn it names unless the turn recorded activity after the hook.
    let stopped = turn
        .as_ref()
        .is_some_and(|turn| stop_matches(&known, turn, activity));
    match end {
        NativeEnd::Ended => Verdict::Idle(Proof { key, file, turn }),
        NativeEnd::Open | NativeEnd::Unknown if stopped => Verdict::Idle(Proof { key, file, turn }),
        NativeEnd::Open => Verdict::Busy(Busy::OpenTurn(turn)),
        NativeEnd::NoStart => Verdict::Unknown(Why::NoTurn),
        NativeEnd::Unknown => Verdict::Unknown(Why::Unreadable),
    }
}

#[cfg(all(test, unix))]
#[path = "readiness_tests.rs"]
mod tests;
