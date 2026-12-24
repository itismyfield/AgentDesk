use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::services::session_host::SessionPresence;

pub use crate::domain::host_observation::{HostKind, HostLiveness, HostPresence};

/// Key a host finds a session by: a process-registry key, a Herdr pane id, a Herdr Core address
/// or a rex `<session>|<block>` pair. The endpoint lives on the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostSessionRef<'a> {
    pub kind: HostKind,
    pub name: &'a str,
}

impl<'a> HostSessionRef<'a> {
    pub(crate) fn process(name: &'a str) -> Self {
        Self {
            kind: HostKind::Process,
            name,
        }
    }

    pub fn herdr_pane(pane_id: &'a str) -> Self {
        Self {
            kind: HostKind::Herdr,
            name: pane_id,
        }
    }
}

impl From<SessionPresence> for HostPresence {
    fn from(value: SessionPresence) -> Self {
        match value {
            SessionPresence::Present => Self::Present,
            SessionPresence::Missing => Self::Missing,
            SessionPresence::ProbeFailed => Self::ProbeFailed,
        }
    }
}

/// Keys the input executor may send; each host adapter owns its own key names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKey {
    Enter,
    Escape,
    CtrlU,
    Left,
    Right,
    Up,
    Down,
    Backspace,
}

impl HostKey {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Enter => "enter",
            Self::Escape => "esc",
            Self::CtrlU => "ctrl+u",
            Self::Left => "left",
            Self::Right => "right",
            Self::Up => "up",
            Self::Down => "down",
            Self::Backspace => "backspace",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostRefusal {
    Unsupported { kind: HostKind, op: &'static str },
    TargetMissing,
    Precondition(String),
}

/// Outcome of a mutating call. `Indeterminate` means some input may have been
/// delivered; multi-step callers and socket hosts after a write produce it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostMutation {
    Confirmed,
    Refused(HostRefusal),
    Indeterminate(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostError {
    Transport(String),
    Timeout,
    Unsupported(HostKind, &'static str),
    /// Error body returned by a socket host; no exit status is invented.
    Remote {
        code: String,
        message: String,
    },
    /// Reply that breaks the typed contract (wrong id, tag, target, truncation).
    Protocol(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HostCapabilities {
    pub create: bool,
}

/// State a TUI reports about itself through OSC 7501.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Osc7501State {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
}

impl Osc7501State {
    pub(super) fn from_reported(state: &str) -> Option<Self> {
        match state {
            "idle" => Some(Self::Idle),
            "working" => Some(Self::Working),
            "done" => Some(Self::Done),
            "blocked" => Some(Self::Blocked),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Osc7501Record {
    pub state: Osc7501State,
    pub turn: Option<u64>,
}

/// The command a TUI offers through OSC 7577 to reopen its conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Osc7577ResumeRecord {
    pub argv: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostOscEvent {
    Status7501(Osc7501Record),
    Exited { exit_code: Option<i32> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostStatusObservation {
    Unsupported,
    Silent,
    Reported(Osc7501Record),
    Exited,
    Unavailable(HostError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostResumeObservation {
    Unsupported,
    NoneReported,
    Available(Osc7577ResumeRecord),
    Unavailable(HostError),
}

/// `started` is the host's own statement that a turn began; `None` is no statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitAck {
    pub mutation: HostMutation,
    pub turn: Option<u64>,
    pub started: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InterruptOutcome {
    Stopped,
    Exited,
    StillWorking,
    SentUnverified,
    Refused(HostRefusal),
    Indeterminate(String),
}

/// A provider setting a running session may take in place; `Fast(None)` turns it around.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveSetting {
    Effort(&'static str),
    Fast(Option<bool>),
}

pub struct SettingRequest<'a> {
    pub setting: LiveSetting,
    pub logical_key: &'a str,
    /// The provider's own session, whose report written after `asked_at` confirms the value.
    pub provider_session: &'a str,
    pub asked_at: SystemTime,
    /// Refuses once the channel no longer runs the execution this was asked for.
    pub current: &'a dyn Fn() -> Result<(), String>,
    pub timeout: Duration,
}

/// The value the provider reports, and whether this request changed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingApplied {
    pub setting: LiveSetting,
    pub changed: bool,
}

pub struct CreateSpec<'a> {
    pub host_name: &'a str,
    pub cwd: &'a Path,
    pub argv: &'a [String],
    pub env: &'a [(String, String)],
    pub idempotency_key: &'a str,
    pub labels: &'a [(&'a str, String)],
}

impl<'a> CreateSpec<'a> {
    /// A spec that only looks for the session an earlier create under this key made.
    pub fn lookup(host_name: &'a str, idempotency_key: &'a str) -> Self {
        Self {
            host_name,
            cwd: Path::new("/"),
            argv: &[],
            env: &[],
            idempotency_key,
            labels: &[],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedSession {
    pub handle: String,
    pub root_pid: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateError {
    NotSent(HostRefusal),
    Indeterminate(String),
    Unsupported,
}

pub struct TerminateRequest<'a> {
    pub reason: &'a str,
    pub cleanup_record: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminateOutcome {
    Closed,
    AlreadyGone,
    Refused(HostRefusal),
    Indeterminate(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKindSource {
    DurableRuntimeKind,
    RuntimeKindMarker,
    ProcessRegistry,
}

/// `Unknown` and `Conflict` must never admit a destroy, recreate or finalize path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKindResolution {
    Known {
        kind: HostKind,
        source: HostKindSource,
    },
    Unknown,
    Conflict {
        first: (HostKind, HostKindSource),
        second: (HostKind, HostKindSource),
    },
}

/// Where a session is hosted. It carries no execution or provider-source identity
/// (nonce, generation, provider session); those stay with their own owners.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedRuntimeLocator {
    pub execution_node: Option<String>,
    pub host_kind: HostKind,
    pub host_session_id: String,
    pub pane: Option<String>,
}
