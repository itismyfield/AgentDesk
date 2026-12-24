use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::HerdrMutation;
use super::herdr_gate::HerdrTarget;
use super::model::{
    HostError, HostKey, HostLiveness, HostMutation, HostStatusObservation, InterruptOutcome,
    LiveSetting, Osc7501State, SettingApplied, SettingRequest, SubmitAck,
};
use super::registry::{CoreExecution, Execution, execution_host};
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::services::claude_tui::host_input::{
    self, EMPTY_COMPOSER_KEYS, HostedPane, InputRefusal, InputRun, StopCause, past_completion,
};
use crate::services::claude_tui::input::TuiInputAction;
#[cfg(unix)]
use crate::services::claude_tui::input::compact::{self, Outcome};
use crate::services::claude_tui::{composer_lock, hook_bundle::statusline, readiness};
use crate::services::codex_tui::signal::CodexPane;
use crate::services::provider::ProviderKind;

pub trait HostedRun: CodexPane {
    fn nonce(&self) -> &str;
    fn rests(&self) -> bool;
    fn ended(&self) -> bool;
    fn pin_cancel(&self) -> bool {
        true
    }
    fn drop_pin(&self) {}
    fn interrupt(&self) -> Result<HostMutation, HostError>;
    fn enter(&self, command: &str) -> InputRun;
    #[cfg(unix)]
    fn compact(&self, claude: bool, logical: &str, current: &dyn Fn() -> bool) -> Outcome;
}

pub fn of(record: &HostedExecution) -> Option<Box<dyn HostedRun>> {
    Some(match execution_host(record)? {
        Execution::Core(core) => core,
        Execution::Herdr(target) => Box::new(target),
    })
}

impl HostedRun for HerdrTarget {
    fn nonce(&self) -> &str {
        self.execution_nonce()
    }

    fn rests(&self) -> bool {
        true
    }

    fn ended(&self) -> bool {
        matches!(self.provider_absent(), Ok(true))
    }

    fn pin_cancel(&self) -> bool {
        self.pin(HerdrMutation::Cancel).is_ok()
    }

    fn drop_pin(&self) {
        self.discard_pin();
    }

    fn interrupt(&self) -> Result<HostMutation, HostError> {
        HerdrTarget::interrupt(self)
    }

    fn enter(&self, command: &str) -> InputRun {
        host_input::run_herdr(self, &TuiInputAction::command(command), None)
    }

    #[cfg(unix)]
    fn compact(&self, claude: bool, logical: &str, current: &dyn Fn() -> bool) -> Outcome {
        match claude {
            true => compact::send(self, logical, current),
            false => crate::services::codex_tui::input::compact::send(self, logical, current),
        }
    }
}

impl HostedPane for HerdrTarget {
    fn host(&self) -> &'static str {
        "herdr"
    }

    fn alive(&self) -> bool {
        self.execution_alive()
    }

    fn present(&self) -> bool {
        HerdrTarget::present(self)
    }

    fn paste(&self, provider: &ProviderKind, frame: &str) -> InputRun {
        let plan = [
            TuiInputAction::PasteBuffer(frame.to_owned()),
            TuiInputAction::Enter,
        ];
        match provider {
            ProviderKind::Codex => host_input::run_codex_herdr(self, &plan, None).run,
            _ => host_input::run_herdr(self, &plan, None),
        }
    }

    fn empty_composer(&self) -> InputRun {
        host_input::run_herdr(self, &[TuiInputAction::EmptyComposer], None)
    }

    #[cfg(unix)]
    fn after_busy(&self, session: &str) {
        host_input::busy::resolve_prior_hold(session.to_owned(), self.clone());
    }
}

impl HostedPane for CoreExecution {
    fn host(&self) -> &'static str {
        self.session().kind.as_str()
    }

    fn alive(&self) -> bool {
        self.liveness() == HostLiveness::Live
    }

    fn present(&self) -> bool {
        !self.gone()
    }

    fn paste(&self, provider: &ProviderKind, frame: &str) -> InputRun {
        typed(match provider {
            ProviderKind::Codex => self.submit(&past_completion(frame)),
            _ => self.submit(frame),
        })
    }

    fn empty_composer(&self) -> InputRun {
        taken(self.press(&[HostKey::CtrlU; EMPTY_COMPOSER_KEYS]))
    }
}

impl CodexPane for CoreExecution {
    fn asks_approval(&self) -> Result<bool, HostError> {
        match self.host().observe_status(self.session()) {
            HostStatusObservation::Unavailable(error) => Err(error),
            HostStatusObservation::Reported(now) => Ok(now.state == Osc7501State::Blocked),
            _ => Ok(false),
        }
    }
}

impl HostedRun for CoreExecution {
    fn nonce(&self) -> &str {
        self.execution_nonce()
    }

    fn rests(&self) -> bool {
        match self.host().observe_status(self.session()) {
            HostStatusObservation::Reported(now) => now.rests(),
            seen => seen == HostStatusObservation::Silent,
        }
    }

    fn ended(&self) -> bool {
        self.gone()
    }

    fn interrupt(&self) -> Result<HostMutation, HostError> {
        Ok(match CoreExecution::interrupt(self)? {
            InterruptOutcome::Refused(why) => HostMutation::Refused(why),
            InterruptOutcome::Indeterminate(why) => HostMutation::Indeterminate(why),
            _ => HostMutation::Confirmed,
        })
    }

    fn enter(&self, command: &str) -> InputRun {
        match taken(self.press(&[HostKey::CtrlS])) {
            InputRun::Applied => typed(self.submit(command)),
            kept => kept,
        }
    }

    #[cfg(unix)]
    fn compact(&self, claude: bool, logical: &str, current: &dyn Fn() -> bool) -> Outcome {
        let observe = || self.host().observe_status(self.session());
        let ready = || !claude || readiness::control_ready(logical, Some(self.nonce()));
        let send = |command: &str| {
            composer_lock::with_composer_mutation_lock(logical, || match claude {
                true => self.enter(command),
                false => typed(self.submit(command)),
            })
        };
        compact::submit(observe, ready, send, current)
    }
}

pub(super) fn typed(sent: Result<SubmitAck, HostError>) -> InputRun {
    taken(sent.map(|ack| ack.mutation))
}

pub(super) fn taken(sent: Result<HostMutation, HostError>) -> InputRun {
    match sent {
        Ok(HostMutation::Confirmed) => InputRun::Applied,
        Ok(HostMutation::Indeterminate(why)) => unclear(why),
        refused => {
            tracing::warn!(?refused, "session input refused");
            InputRun::Refused(InputRefusal::Unknown)
        }
    }
}

pub(super) fn unclear(why: String) -> InputRun {
    InputRun::Indeterminate {
        confirmed: 1,
        cause: StopCause::Send(why),
    }
}

pub fn apply_setting(
    pane: &dyn HostedRun,
    request: &SettingRequest<'_>,
) -> Result<SettingApplied, String> {
    let asked_at = seconds(request.asked_at)?;
    wait(request.timeout, || ready_pane(pane, request.logical_key))?;
    composer_lock::with_composer_mutation_lock(request.logical_key, || {
        (request.current)()?;
        ready_pane(pane, request.logical_key)?;
        let applied = match request.setting {
            LiveSetting::Effort(level) => effort(pane, request, asked_at, level),
            LiveSetting::Fast(desired) => fast(pane, request, asked_at, desired),
        }?;
        (request.current)().map_err(|why| format!("적용 미확인: {why}"))?;
        Ok(applied)
    })
}

fn seconds(at: SystemTime) -> Result<f64, String> {
    let since = at.duration_since(UNIX_EPOCH);
    since
        .map(|since| since.as_secs_f64())
        .map_err(|error| error.to_string())
}

fn effort(
    pane: &dyn HostedRun,
    request: &SettingRequest<'_>,
    asked_at: f64,
    level: &'static str,
) -> Result<SettingApplied, String> {
    submit(pane, request.timeout, &format!("/effort {level}"), || {
        let report = record(request.provider_session, asked_at)?;
        let seen = &report["effort"]["level"];
        (seen.as_str() == Some(level))
            .then_some(())
            .ok_or_else(|| format!("effort.level 불일치: `{seen}`"))
    })?;
    Ok(SettingApplied {
        setting: request.setting,
        changed: true,
    })
}

fn fast(
    pane: &dyn HostedRun,
    request: &SettingRequest<'_>,
    asked_at: f64,
    desired: Option<bool>,
) -> Result<SettingApplied, String> {
    let read = |after| {
        record(request.provider_session, after)?["fast_mode"]
            .as_bool()
            .ok_or_else(|| "fast_mode 없는 기록".to_string())
    };
    let before = wait(request.timeout, || read(asked_at))?;
    let next = desired.unwrap_or(!before);
    let applied = SettingApplied {
        setting: LiveSetting::Fast(Some(next)),
        changed: next != before,
    };
    if !applied.changed {
        return Ok(applied);
    }
    let sent_at = seconds(SystemTime::now())?;
    let command = format!("/fast {}", if next { "on" } else { "off" });
    ready_pane(pane, request.logical_key)?;
    submit(pane, request.timeout, &command, || {
        let seen = read(sent_at)?;
        (seen == next)
            .then_some(())
            .ok_or_else(|| format!("fast_mode 불일치: `{seen}`"))
    })
    .map_err(|error| format!("적용 미확인: {error}"))?;
    Ok(applied)
}

fn wait<T>(timeout: Duration, mut observe: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    let deadline = Instant::now() + timeout;
    loop {
        let reason = match observe() {
            Ok(value) => return Ok(value),
            Err(reason) => reason,
        };
        if Instant::now() >= deadline {
            return Err(reason);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn ready_pane(pane: &dyn HostedRun, logical: &str) -> Result<(), String> {
    (pane.rests() && readiness::control_ready(logical, Some(pane.nonce())))
        .then_some(())
        .ok_or("pane ready 대기 시간 초과".into())
}

fn submit(
    pane: &dyn HostedRun,
    timeout: Duration,
    command: &str,
    applied: impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    pane.enter(command)
        .into_legacy()
        .and_then(|()| wait(timeout, applied))
}

fn record(session: &str, after: f64) -> Result<Value, String> {
    let path = statusline::record_path(&statusline::record_dir(), session);
    let bytes = std::fs::read(path).map_err(|_| "기록 없음")?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| "기록 형식 미확인")?;
    if value["session_id"].as_str() != Some(session) {
        return Err("다른 session_id 기록".into());
    }
    if !value["written_at"].as_f64().is_some_and(|at| at > after) {
        return Err("오래된 written_at 기록".into());
    }
    Ok(value)
}
