use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::services::session_host::SessionPresence;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostedUnknown {
    NoStoredEvidence,
    EndpointChanged,
    MarkerLost,
    NotObserved,
    ProbeFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostedMismatch {
    OtherPane,
    OtherHostMarker,
    OtherNonce,
    RootReplaced,
    ProviderReplaced,
    ProviderExited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostRecovery {
    SameExecution,
    Gone,
    Withheld(HostedMismatch),
    Unknown(HostedUnknown),
}

pub use crate::domain::host_observation::{HostKind, HostLiveness, HostPresence};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostSessionRef<'a> {
    pub kind: HostKind,
    pub name: &'a str,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKey {
    Enter,
    Escape,
    Up,
    Down,
    AltM,
    CtrlS,
    CtrlU,
    Digit(&'static str),
}

impl HostKey {
    pub fn digit(number: usize) -> Option<Self> {
        const DIGITS: [&str; 9] = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];
        DIGITS.get(number.checked_sub(1)?).copied().map(Self::Digit)
    }

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Enter => "enter",
            Self::Escape => "esc",
            Self::Up => "up",
            Self::Down => "down",
            Self::AltM => "alt+m",
            Self::CtrlS => "ctrl+s",
            Self::CtrlU => "ctrl+u",
            Self::Digit(digit) => digit,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostRefusal {
    Unsupported { kind: HostKind, op: &'static str },
    TargetMissing,
    NotReady(String),
    WaitingForChoice,
    Precondition(String),
}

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
    Protocol(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HostCapabilities {
    pub create: bool,
}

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
pub enum BlockedKind {
    Permission,
    Question,
    Auth,
}

pub fn agy_question(kind: Option<BlockedKind>) -> String {
    match kind {
        Some(BlockedKind::Auth) => "작업 창에서 로그인해 주세요.",
        Some(BlockedKind::Permission) => "작업 창에서 요청한 권한을 확인하고 직접 선택해 주세요.",
        _ => "작업 창에서 질문을 확인하고 답해 주세요.",
    }
    .to_owned()
}
fn old_question(kind: Option<BlockedKind>) -> String {
    let asked = match kind {
        Some(BlockedKind::Auth) => "로그인을",
        Some(BlockedKind::Permission) => "폴더 신뢰나 권한을",
        Some(BlockedKind::Question) | None => "확인을",
    };
    format!("화면 agy가 {asked} 묻고 있어요. 대신 누르지 않았으니 터미널에서 직접 답해 주세요.")
}

pub fn is_agy_question(text: &str) -> bool {
    let kinds = [None, Some(BlockedKind::Auth), Some(BlockedKind::Permission)];
    kinds
        .into_iter()
        .any(|kind| agy_question(kind) == text || old_question(kind) == text)
}

#[derive(Clone, Eq)]
pub struct Osc7501Record {
    pub state: Osc7501State,
    pub turn: Option<u64>,
    pub kind: Option<BlockedKind>,
    pub reported_at: Option<i64>,
    pub(super) rex_micros: Option<i64>,
    pub status_id: Option<String>,
    window: Option<std::sync::Arc<(String, String)>>,
}

impl PartialEq for Osc7501Record {
    fn eq(&self, other: &Self) -> bool {
        self.turn == other.turn && self.same_report(other)
    }
}

impl std::fmt::Debug for Osc7501Record {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        (self.state, self.turn, self.kind).fmt(f)
    }
}

impl Osc7501Record {
    pub fn message(&self) -> &str {
        self.window.as_ref().map_or("", |w| &w.1)
    }

    pub fn says(&self, msg: &str) -> bool {
        self.window.is_some() && self.message() == msg
    }

    pub fn window_stamp(&self) -> Option<i64> {
        self.reported_at.map(|ms| self.rex_micros.unwrap_or(ms))
    }

    pub(super) fn unlabelled(&self) -> bool {
        let blank = |(title, msg): &(String, String)| title.is_empty() && msg.is_empty();
        self.status_id.is_none() && self.window.as_deref().is_some_and(blank)
    }

    #[cfg(unix)]
    pub(crate) fn root(record: &serde_json::Value, turn: Option<u64>) -> Option<Self> {
        if record["id"].as_str().is_some_and(|id| !id.is_empty()) {
            return None;
        }
        let state = Osc7501State::from_reported(record["state"].as_str()?)?;
        let mut report = Self {
            state,
            turn,
            kind: None,
            reported_at: None,
            rex_micros: None,
            status_id: None,
            window: None,
        };
        if state == Osc7501State::Blocked {
            report.kind = match record["kind"].as_str() {
                Some("permission") => Some(BlockedKind::Permission),
                Some("question") => Some(BlockedKind::Question),
                Some("auth") => Some(BlockedKind::Auth),
                _ => None,
            };
            let text = |field: &str| record[field].as_str().unwrap_or_default();
            report.window = Some((text("title").into(), text("msg").into()).into());
        }
        Some(report)
    }

    pub(super) fn same_report(&self, newer: &Self) -> bool {
        self.status_id == newer.status_id
            && (self.state, self.kind, &self.window) == (newer.state, newer.kind, &newer.window)
    }

    pub fn older_than(&self, turn: Option<u64>) -> bool {
        self.turn.zip(turn).is_some_and(|(new, old)| new < old)
    }

    pub fn rests(&self) -> bool {
        !matches!(self.state, Osc7501State::Working | Osc7501State::Blocked)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Osc7577ResumeRecord {
    pub argv: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostOscEvent {
    Status7501(Osc7501Record),
    Exited { exit_code: Option<i64> },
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveSetting {
    Effort(&'static str),
    Fast(Option<bool>),
}

pub struct SettingRequest<'a> {
    pub setting: LiveSetting,
    pub channel_model: Option<&'a str>,
    pub logical_key: &'a str,
    pub provider_session: &'a str,
    pub current: &'a dyn Fn() -> Result<(), String>,
    pub timeout: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingApplied {
    pub setting: LiveSetting,
    pub changed: bool,
    pub relaunch: Option<String>,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SettingError {
    #[error("{0}")]
    NotSent(String),
    #[error("{0}")]
    Unconfirmed(String),
}

impl From<String> for SettingError {
    fn from(why: String) -> Self {
        Self::NotSent(why)
    }
}

pub struct CreateSpec<'a> {
    pub host_name: &'a str,
    pub cwd: &'a Path,
    pub argv: &'a [String],
    pub env: &'a [(String, String)],
    pub idempotency_key: &'a str,
    pub labels: &'a [(&'a str, String)],
}

#[cfg(unix)]
impl CreateSpec<'_> {
    pub(super) fn window_name(&self) -> Option<String> {
        let (_, id) = self.labels.iter().find(|(key, _)| *key == "adk_provider")?;
        let provider = crate::domain::provider::ProviderKind::from_str(id)?;
        Some(provider.display_name().into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedSession {
    pub handle: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateError {
    NotSent(HostRefusal),
    Indeterminate(String),
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminateOutcome {
    Closed,
    AlreadyGone,
    Refused(HostRefusal),
    Indeterminate(String),
}
