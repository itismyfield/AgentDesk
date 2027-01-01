#[cfg(unix)]
use std::io::{BufRead, Seek};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(unix)]
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::domain::provider::ProviderKind;

#[cfg(unix)]
use crate::services::codex_tui::signal::CodexPane;
#[cfg(unix)]
use crate::services::provider::cancel_token_claude_interrupt::HostedTurnStart;
#[cfg(unix)]
use crate::services::tui_o::writer::input_facts::native::MembershipReceipt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostedNotSent {
    Idle,
    Unobserved,
    Pending,
    Generation,
    Identity,
    Holder,
    Gate,
    SwitchOff,
    Duplicate,
    NotAdmitted,
    AuthorityUnavailable,
    SettlementUnavailable,
}

#[cfg(unix)]
impl From<crate::services::chat::native_owners::control::BeginError> for HostedNotSent {
    fn from(error: crate::services::chat::native_owners::control::BeginError) -> Self {
        use crate::services::chat::native_owners::control::BeginError::*;
        match error {
            Superseded => Self::Generation,
            Ambiguous => Self::Identity,
            Uncommitted => Self::Pending,
            Unavailable(_) => Self::AuthorityUnavailable,
        }
    }
}

impl HostedNotSent {
    pub fn reason(self) -> &'static str {
        use HostedNotSent::*;
        match self {
            Idle => "idle",
            Unobserved => "unobserved",
            Pending => "pending",
            Generation => "generation",
            Identity => "identity",
            Holder => "holder",
            Gate => "gate",
            SwitchOff => "switch_off",
            Duplicate => "duplicate",
            NotAdmitted => "not_admitted",
            AuthorityUnavailable => "authority_unavailable",
            SettlementUnavailable => "settlement_unavailable",
        }
    }
}

pub(super) fn user_command(reason: &str) -> bool {
    matches!(
        reason,
        "/stop" | "!stop" | "!cc stop" | "!skill stop" | "/skill stop" | "/cc stop"
    )
}

pub(super) fn command_deadline(provider: &ProviderKind) -> Option<Instant> {
    (*provider == ProviderKind::Codex).then(crate::services::queue::codex_stop_deadline)
}

#[cfg(unix)]
pub(super) fn source_matches(
    channel: u64,
    logical: &str,
    nonce: &str,
    provider: &ProviderKind,
    path: &str,
) -> bool {
    use crate::services::tui_prompt_dedupe::binding_events::{self, BindingTarget};
    let Ok(events) = binding_events::binding_events_since(channel, 0) else {
        return false;
    };
    let Some(event) = events.iter().rev().find(|event| {
        event.tmux_session == logical && !matches!(event.new, BindingTarget::Rejected { .. })
    }) else {
        return false;
    };
    if event.execution_nonce.as_deref() != Some(nonce) || event.provider != provider.as_str() {
        return false;
    }
    let source = match &event.new {
        BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } => source,
        _ => return false,
    };
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    source.path == Path::new(path)
        && crate::services::tui_o::shadow::capture::file_identity(&meta) == (source.dev, source.ino)
}

#[cfg(unix)]
#[derive(Clone, Debug)]
pub(super) struct CodexStopTurnIdentity {
    pub(super) path: PathBuf,
    file: (u64, u64),
    started_at: u64,
    observed_end: u64,
    pub(super) turn_id: String,
    pub(super) started_time: Option<chrono::DateTime<chrono::Utc>>,
    pub(super) opener: Option<String>,
    activity: Option<chrono::DateTime<chrono::Utc>>,
}

#[cfg(unix)]
impl CodexStopTurnIdentity {
    pub(super) fn observe(path: &Path) -> Result<Option<Self>, ()> {
        match Self::scan(path, true) {
            Some(None) => Self::scan(path, false).ok_or(()),
            scanned => scanned.ok_or(()),
        }
    }

    fn scan(path: &Path, tail: bool) -> Option<Option<Self>> {
        let mut file = std::fs::File::open(path).ok()?;
        let meta = file.metadata().ok()?;
        let identity = (meta.dev(), meta.ino());
        let start = match tail {
            true => meta.len().saturating_sub(256 * 1024),
            false => 0,
        };
        file.seek(std::io::SeekFrom::Start(start)).ok()?;
        let mut reader = std::io::BufReader::new(file);
        let (mut line, mut offset, mut active) = (String::new(), start, None::<Self>);
        if start > 0 {
            offset += reader.read_line(&mut line).ok()? as u64;
        }
        loop {
            line.clear();
            let position = offset;
            let read = reader.read_line(&mut line).ok()?;
            if read == 0 {
                if let Some(turn) = &mut active {
                    turn.observed_end = offset;
                }
                return Some(active);
            }
            offset += read as u64;
            let line = line.strip_suffix('\n')?;
            let record: serde_json::Value = serde_json::from_str(line).ok()?;
            let payload = &record["payload"];
            if let Some(turn) = active.as_mut()
                && turn.opener.is_none()
                && MembershipReceipt::codex_user(&record)
                && payload["internal_chat_message_metadata_passthrough"]["turn_id"]
                    .as_str()
                    .is_none_or(|id| id == turn.turn_id)
            {
                turn.opener = Some(MembershipReceipt::codex_row(position, line.as_bytes()).0);
            }
            let at = record["timestamp"].as_str().and_then(|at| at.parse().ok());
            if let Some(turn) = active.as_mut()
                && crate::services::codex_tui::busy_inject::records_activity(&record, &turn.turn_id)
                && let Some(at) = at
            {
                turn.activity = Some(turn.activity.map_or(at, |previous| previous.max(at)));
            }
            if record["type"].as_str() != Some("event_msg") {
                continue;
            }
            let id = payload["turn_id"].as_str();
            match payload["type"].as_str() {
                Some("task_started") => {
                    let id = id.filter(|id| !id.is_empty())?;
                    active = Some(Self {
                        path: path.to_owned(),
                        file: identity,
                        started_at: position,
                        observed_end: offset,
                        turn_id: id.to_owned(),
                        started_time: at,
                        opener: None,
                        activity: None,
                    });
                }
                Some("task_complete" | "turn_aborted" | "error") => {
                    if id.is_none() && payload["type"] != "error"
                        || id == active.as_ref().map(|turn| turn.turn_id.as_str())
                    {
                        active = None;
                    }
                }
                _ => {}
            }
        }
    }

    fn same_turn(&self, other: &Self) -> bool {
        self.path == other.path
            && self.file == other.file
            && self.started_at == other.started_at
            && self.turn_id == other.turn_id
            && self.started_time == other.started_time
    }

    pub(super) fn current(&self) -> Result<Self, HostedNotSent> {
        match Self::observe(&self.path) {
            Ok(Some(now)) if self.same_turn(&now) => Ok(now),
            Ok(None) => Err(HostedNotSent::Idle),
            Ok(Some(_)) => Err(HostedNotSent::Identity),
            Err(()) => Err(HostedNotSent::Unobserved),
        }
    }

    pub(super) fn stopped(&self, nonce: &str) -> bool {
        crate::services::codex_tui::readiness::stop_hook_matches(
            &self.path,
            nonce,
            &self.turn_id,
            self.activity,
        )
    }

    pub(super) fn aborted_since_observation(&self) -> Option<bool> {
        let offset = self.observed_end;
        let mut file = std::fs::File::open(&self.path).ok()?;
        let meta = file.metadata().ok()?;
        if (meta.dev(), meta.ino()) != self.file || meta.len() < offset {
            return None;
        }
        file.seek(std::io::SeekFrom::Start(offset)).ok()?;
        let mut aborted = false;
        let mut reader = std::io::BufReader::new(file);
        let mut line = String::new();
        while reader.read_line(&mut line).ok()? != 0 {
            let row: serde_json::Value = serde_json::from_str(line.strip_suffix('\n')?).ok()?;
            let p = &row["payload"];
            if MembershipReceipt::codex_user(&row)
                || row["type"] == "turn_context"
                || p["item"]["type"] == "UserMessage"
            {
                return None;
            }
            if row["type"] == "event_msg" {
                match p["type"].as_str()? {
                    "turn_aborted"
                        if p["turn_id"] == self.turn_id
                            && p["reason"].as_str().is_none_or(|r| r == "interrupted") =>
                    {
                        aborted = true
                    }
                    "turn_aborted" | "task_complete" | "error" | "task_started"
                    | "user_message" => return None,
                    _ => {}
                }
            }
            line.clear();
        }
        Some(aborted)
    }

    pub(super) fn recheck(&self, nonce: &str, pane: &dyn CodexPane) -> Result<Self, HostedNotSent> {
        let now = self.current()?;
        if now.stopped(nonce) {
            return Err(HostedNotSent::Unobserved);
        }
        status_readable(pane)?;
        Ok(now)
    }

    pub(super) fn is_own(
        &self,
        start: &HostedTurnStart,
        seen: Option<&str>,
    ) -> Result<(), HostedNotSent> {
        use crate::services::provider::cancel_token_claude_interrupt::OwnTurnRead;
        if self.path != start.source || start.file.is_some_and(|file| file != self.file) {
            return Err(HostedNotSent::Identity);
        }
        let own = start.codex_own_turn().map_err(|read| match read {
            OwnTurnRead::Foreign => HostedNotSent::Identity,
            OwnTurnRead::NotYet => HostedNotSent::Pending,
            OwnTurnRead::Unreadable => HostedNotSent::Unobserved,
        })?;
        let rewritten = seen.is_some_and(|seen| seen != own.turn_id);
        if own.started_at != self.started_at || own.turn_id != self.turn_id || rewritten {
            return Err(HostedNotSent::Identity);
        }
        Ok(())
    }
}

#[cfg(unix)]
pub(super) fn status_readable(pane: &dyn CodexPane) -> Result<(), HostedNotSent> {
    match pane.blocked_on() {
        Ok(_) => Ok(()),
        Err(_) => Err(HostedNotSent::Unobserved),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostedDelivery {
    Sent,
    CommandsStopped(usize),
    NotSent(HostedNotSent),
    Indeterminate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostedStop {
    Requested(HostedDelivery),
    Settled,
    AlreadyRequested,
    Refused(HostedNotSent),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StopObservation {
    pub intent: &'static str,
    pub delivery: &'static str,
    pub reason: Option<&'static str>,
    pub settlement: Option<&'static str>,
}

impl HostedStop {
    pub fn observation(self) -> StopObservation {
        let (intent, delivery, reason, settlement) = match self {
            Self::Requested(HostedDelivery::Sent | HostedDelivery::CommandsStopped(_)) => {
                ("recorded", "sent", None, Some("host_owned"))
            }
            Self::Requested(HostedDelivery::Indeterminate) => {
                ("recorded", "indeterminate", None, Some("host_owned"))
            }
            Self::Requested(HostedDelivery::NotSent(reason)) => (
                "recorded",
                "not_sent",
                Some(reason.reason()),
                Some("host_owned"),
            ),
            Self::Settled => ("recorded", "not_sent", Some("idle"), Some("settled")),
            Self::AlreadyRequested => ("already_recorded", "not_sent", Some("duplicate"), None),
            Self::Refused(reason) => ("refused", "not_sent", Some(reason.reason()), None),
        };
        StopObservation {
            intent,
            delivery,
            reason,
            settlement,
        }
    }

    pub fn reply(self) -> &'static str {
        use super::notice::{ALREADY_STOPPING_RESPONSE, STOPPING_RESPONSE, UNCONFIRMED_RESPONSE};
        use HostedNotSent::*;
        let reason = match self {
            Self::Requested(HostedDelivery::Sent | HostedDelivery::CommandsStopped(_)) => {
                return STOPPING_RESPONSE;
            }
            Self::Requested(HostedDelivery::Indeterminate) => return UNCONFIRMED_RESPONSE,
            Self::Settled => {
                return "이미 끝난 작업을 확인하고 대기열을 열었어요. 중지 키는 보내지 않았어요.";
            }
            Self::AlreadyRequested => return ALREADY_STOPPING_RESPONSE,
            Self::Requested(HostedDelivery::NotSent(reason)) | Self::Refused(reason) => reason,
        };
        match reason {
            Pending if matches!(self, Self::Requested(_)) => {
                "작업 연결·시작 확인 전이라 아직 중지 키를 보내지 않았어요. 요청을 유지하고 종료 기록을 기다려요."
            }
            Pending => "작업 연결·시작 확인 전이라 아직 중지 키를 보내지 않았어요.",
            Idle => {
                "실행 중인지 확인하지 못해 중지 키를 보내지 않았어요. 종료 여부는 계속 확인해요."
            }
            Unobserved => {
                "작업 상태를 읽지 못해 중지 키를 보내지 않았어요. 터미널 창에서 상태를 확인해 주세요."
            }
            Generation => {
                "그 사이 다른 작업이 시작돼 멈추지 않았어요. 지금 작업을 멈추려면 다시 눌러 주세요."
            }
            Identity => "요청한 턴과 출력 파일의 식별 정보가 맞지 않아 중지 키를 보내지 않았어요.",
            Holder => "요청을 받은 컴퓨터가 채널 담당이 아니라 중지 키를 보내지 않았어요.",
            Gate => "입력 단계에서 요청을 거절해 중지 키를 보내지 않았어요.",
            SwitchOff => "중지 키 설정이 꺼져 있어 키를 보내지 않았어요.",
            NotAdmitted => "이 종류의 요청에는 중지 키를 보낼 수 없어 보내지 않았어요.",
            AuthorityUnavailable => "작업을 멈출 권한을 확인할 수 없어 중지 키를 보내지 않았어요.",
            SettlementUnavailable => {
                "작업이 끝났는지 확인할 수 없어 멈추지 않았어요. 작업 상태를 확인한 뒤 다시 눌러 주세요."
            }
            Duplicate => ALREADY_STOPPING_RESPONSE,
        }
    }
}
