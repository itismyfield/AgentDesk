use std::io::{BufRead, Seek};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::services::codex_tui::signal::{CodexPane, awaits_answer};
use crate::services::provider::cancel_token_claude_interrupt::HerdrTurnStart;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HerdrNotSent {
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
    SettlementUnavailable,
}

impl HerdrNotSent {
    pub fn reason(self) -> &'static str {
        use HerdrNotSent::*;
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
            SettlementUnavailable => "settlement_unavailable",
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct CodexStopTurnIdentity {
    path: PathBuf,
    file: (u64, u64),
    started_at: u64,
    turn_id: String,
    pub(super) started_time: Option<chrono::DateTime<chrono::Utc>>,
    activity: Option<chrono::DateTime<chrono::Utc>>,
}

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
                return Some(active);
            }
            offset += read as u64;
            if !line.ends_with('\n') {
                return None;
            }
            let record: serde_json::Value = serde_json::from_str(&line).ok()?;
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
            let payload = &record["payload"];
            match payload["type"].as_str() {
                Some("task_started") => {
                    let id = payload["turn_id"].as_str().filter(|id| !id.is_empty())?;
                    active = Some(Self {
                        path: path.to_owned(),
                        file: identity,
                        started_at: position,
                        turn_id: id.to_owned(),
                        started_time: at,
                        activity: None,
                    });
                }
                Some("task_complete" | "turn_aborted") => {
                    if payload["turn_id"].as_str().is_none()
                        || active.as_ref().is_some_and(|turn| {
                            payload["turn_id"].as_str() == Some(turn.turn_id.as_str())
                        })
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

    pub(super) fn current(&self) -> Result<Self, HerdrNotSent> {
        match Self::observe(&self.path) {
            Ok(Some(now)) if self.same_turn(&now) => Ok(now),
            Ok(None) => Err(HerdrNotSent::Idle),
            Ok(Some(_)) => Err(HerdrNotSent::Identity),
            Err(()) => Err(HerdrNotSent::Unobserved),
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

    pub(super) fn recheck(&self, nonce: &str, pane: &dyn CodexPane) -> Result<(), HerdrNotSent> {
        if self.current()?.stopped(nonce) {
            return Err(HerdrNotSent::Unobserved);
        }
        self.unasked(nonce, pane)
    }

    pub(super) fn unasked(&self, nonce: &str, pane: &dyn CodexPane) -> Result<(), HerdrNotSent> {
        match awaits_answer(pane, nonce, &self.path) {
            Ok(false) => Ok(()),
            Ok(true) | Err(_) => Err(HerdrNotSent::Unobserved),
        }
    }

    pub(super) fn is_own(
        &self,
        start: &HerdrTurnStart,
        seen: Option<&str>,
    ) -> Result<(), HerdrNotSent> {
        use crate::services::provider::cancel_token_claude_interrupt::OwnTurnRead;
        if self.path != start.source
            || start.file.is_some_and(|file| file != self.file)
            || self.started_at < start.offset
        {
            return Err(HerdrNotSent::Identity);
        }
        let own = start.codex_own_turn().map_err(|read| match read {
            OwnTurnRead::Foreign => HerdrNotSent::Identity,
            OwnTurnRead::Unreadable | OwnTurnRead::NotYet => HerdrNotSent::Unobserved,
        })?;
        let rewritten = seen.is_some_and(|seen| seen != own.turn_id);
        if own.started_at != self.started_at || own.turn_id != self.turn_id || rewritten {
            return Err(HerdrNotSent::Identity);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HerdrDelivery {
    Sent,
    NotSent(HerdrNotSent),
    Indeterminate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HerdrStop {
    Requested(HerdrDelivery),
    AlreadyRequested,
    Refused(HerdrNotSent),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StopObservation {
    pub intent: &'static str,
    pub delivery: &'static str,
    pub reason: Option<&'static str>,
    pub settlement: Option<&'static str>,
}

impl HerdrStop {
    pub fn observation(self) -> StopObservation {
        let (intent, delivery, reason, settlement) = match self {
            Self::Requested(HerdrDelivery::Sent) => ("recorded", "sent", None, Some("host_owned")),
            Self::Requested(HerdrDelivery::Indeterminate) => {
                ("recorded", "indeterminate", None, Some("host_owned"))
            }
            Self::Requested(HerdrDelivery::NotSent(reason)) => (
                "recorded",
                "not_sent",
                Some(reason.reason()),
                Some("host_owned"),
            ),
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
        use HerdrNotSent::*;
        let reason = match self {
            Self::Requested(HerdrDelivery::Sent) => {
                return "중지 키를 보냈어요. 작업 종료 기록을 기다려요. 턴은 provider가 유지해요.";
            }
            Self::Requested(HerdrDelivery::Indeterminate) => {
                return "중지 키 전달을 확인하지 못했어요. 재전송하지 않고 종료 기록을 기다려요. 턴은 provider가 유지해요.";
            }
            Self::AlreadyRequested => {
                return "이미 중지 요청을 받았어요. 키를 추가로 보내지 않아요.";
            }
            Self::Requested(HerdrDelivery::NotSent(reason)) | Self::Refused(reason) => reason,
        };
        match reason {
            Pending => {
                if matches!(self, Self::Requested(_)) {
                    "작업 연결·시작 확인을 기다리는 중이라 아직 중지 키를 보내지 않았어요. 요청은 유지하고 종료 기록을 기다려요."
                } else {
                    "작업 연결·시작 확인을 기다리는 중이라 아직 중지 키를 보내지 않았어요."
                }
            }
            Idle => "실행 중임을 확인하지 못해 키를 보내지 않았어요. 종료 여부는 계속 확인해요.",
            Unobserved => "작업 상태를 읽지 못해 중지 키를 보내지 않았어요.",
            Generation => "요청한 턴의 세대가 바뀌어 중지 키를 보내지 않았어요.",
            Identity => "요청한 턴·출력 파일의 식별이 맞지 않아 중지 키를 보내지 않았어요.",
            Holder => "이 노드가 현재 채널 holder가 아니어서 중지 키를 보내지 않았어요.",
            Gate => "입력 gate가 요청을 거절해 중지 키를 보내지 않았어요.",
            SwitchOff => "Herdr 중지 키 설정이 꺼져 있어 키를 보내지 않았어요.",
            NotAdmitted => "이 종류의 요청으로는 Herdr 중지 키를 보낼 수 없어요.",
            SettlementUnavailable => {
                "Herdr 종료 기록 정산이 아직 활성화되지 않아 키를 보내지 않았어요."
            }
            Duplicate => "이미 중지 요청을 받았어요. 키를 추가로 보내지 않아요.",
        }
    }
}
