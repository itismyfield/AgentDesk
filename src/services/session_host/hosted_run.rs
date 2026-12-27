use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use super::HerdrMutation;
use super::herdr_gate::HerdrTarget;
use super::model::{
    HostError, HostKey, HostLiveness, HostMutation, HostStatusObservation, InterruptOutcome,
    LiveSetting, Osc7501State, SettingApplied, SettingError, SettingRequest, SubmitAck,
};
use super::registry::{CoreExecution, Execution, execution_host};
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::domain::provider::ProviderKind;
use crate::services::claude_tui::host_input::{
    self, EMPTY_COMPOSER_KEYS, HostedPane, InputRefusal, InputRun, StopCause, past_completion,
};
use crate::services::claude_tui::input::TuiInputAction;
#[cfg(unix)]
use crate::services::claude_tui::input::compact::{self, Outcome};
use crate::services::claude_tui::session::atomic_replace_preserving_permissions;
use crate::services::claude_tui::{composer_lock, hook_bundle::statusline, readiness};
use crate::services::codex_tui::busy_inject::Veto;
use crate::services::codex_tui::signal::{CodexPane, awaits_answer};
use crate::services::tui_prompt_dedupe::binding_context::execution_context;

pub trait HostedRun: CodexPane {
    fn nonce(&self) -> &str;
    fn rests(&self) -> bool;
    fn working(&self) -> bool {
        false
    }
    fn ended(&self) -> bool;
    fn cancel_wait(&self) -> Duration {
        super::herdr_gate::HERDR_MUTATION_WAIT
    }
    fn pin_cancel(&self, wait: Duration) -> bool;
    fn drop_pin(&self);
    fn interrupt(&self) -> Result<HostMutation, HostError>;
    fn enter(&self, command: &str) -> InputRun;
    #[cfg(unix)]
    fn compact(&self, claude: bool, logical: &str, current: &compact::BoundCheck<'_>) -> Outcome;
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

    fn pin_cancel(&self, wait: Duration) -> bool {
        self.pin(HerdrMutation::Cancel(wait)).is_ok()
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
    fn compact(&self, claude: bool, logical: &str, current: &compact::BoundCheck<'_>) -> Outcome {
        match claude {
            true => compact::send(self, logical, current),
            false => crate::services::codex_tui::input::compact::send(self, logical, &|| {
                current() == Some(true)
            }),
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

    fn admit(&self, rollout: &Path) -> Result<(), Veto> {
        self.alive().then_some(()).ok_or(Veto::PaneUnavailable)?;
        match awaits_answer(self, self.execution_nonce(), rollout) {
            Ok(false) => Ok(()),
            Ok(true) => Err(Veto::Modal),
            Err(_) => Err(Veto::PaneUnavailable),
        }
    }
}

impl HostedRun for CoreExecution {
    fn nonce(&self) -> &str {
        self.execution_nonce()
    }

    fn rests(&self) -> bool {
        self.rests()
    }

    fn working(&self) -> bool {
        matches!(self.host().observe_status(self.session()),
            HostStatusObservation::Reported(now) if now.state == Osc7501State::Working)
    }

    fn ended(&self) -> bool {
        self.gone()
    }

    fn cancel_wait(&self) -> Duration {
        super::herdr_gate::CORE_MUTATION_WAIT
    }

    fn pin_cancel(&self, wait: Duration) -> bool {
        let mut pinned = self.cancel_pin.lock();
        *pinned = None;
        *pinned = self.permit(HerdrMutation::Cancel(wait)).ok();
        pinned.is_some()
    }

    fn drop_pin(&self) {
        self.cancel_pin.lock().take();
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
    fn compact(&self, claude: bool, logical: &str, current: &compact::BoundCheck<'_>) -> Outcome {
        let observe = || self.host().observe_status(self.session());
        let ready = || !claude || readiness::control_ready(logical, Some(self.nonce()));
        let send = |command: &str, current: &dyn Fn() -> bool| {
            let refused = || InputRun::Refused(InputRefusal::IdentityMismatch);
            if !current() {
                return refused();
            }
            if !claude {
                return typed(self.submit(command));
            }
            readiness::compacting(
                logical,
                || match taken(self.press(&[HostKey::CtrlS])) {
                    InputRun::Applied if current() => typed(self.submit(command)),
                    InputRun::Applied => refused(),
                    kept => kept,
                },
                |run| *run == InputRun::Applied,
            )
        };
        compact::submit(
            logical,
            observe,
            ready,
            send,
            current,
            Duration::from_millis(500),
        )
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

pub fn apply_setting<G>(
    pane: &dyn HostedRun,
    request: &SettingRequest<'_>,
    acquire_idle: impl Fn() -> Option<G>,
) -> Result<SettingApplied, SettingError> {
    let logical = request.logical_key;
    let (mut applied, sent_at, was, shared) = wait(request.timeout, || {
        ready_pane(pane, logical)?;
        let _transition = acquire_idle().ok_or(BUSY)?;
        composer_lock::try_with_composer_mutation_lock(logical, || {
            let before = record(request.provider_session, 0.0).unwrap_or_default();
            let was = before["model"]["id"].as_str().unwrap_or("").to_owned();
            let mut relaunch = None;
            let (setting, command) = match request.setting {
                LiveSetting::Effort(level) => (request.setting, Some(format!("/effort {level}"))),
                LiveSetting::Fast(desired) => {
                    let fast = before["fast_mode"].as_bool().ok_or("fast_mode 없는 기록")?;
                    let next = desired.unwrap_or(!fast);
                    let own = request.channel_model.filter(|own| !own.starts_with(&was));
                    relaunch = own.filter(|_| fast && !next).map(str::to_owned);
                    let command = (next != fast && relaunch.is_none())
                        .then(|| format!("/fast {}", if next { "on" } else { "off" }));
                    (LiveSetting::Fast(Some(next)), command)
                }
            };
            if let Err(reason) = (request.current)() {
                return Ok(Err(SettingError::NotSent(reason)));
            }
            ready_pane(pane, logical)?;
            let applied = SettingApplied {
                setting,
                changed: command.is_some(),
                relaunch,
                note: String::new(),
            };
            let shared = shared_settings(pane.nonce());
            let sent_at = seconds(SystemTime::now())?;
            let sent = command.map_or(Ok(()), |command| {
                let run = pane.enter(&command);
                let why = match run.unsent() {
                    true => SettingError::NotSent,
                    false => SettingError::Unconfirmed,
                };
                run.into_legacy().map_err(why)
            });
            Ok(sent.map(|()| (applied, sent_at, was, shared)))
        })
        .ok_or(BUSY)?
    })??;
    if !applied.changed {
        return Ok(applied);
    }
    let (at, written) = match applied.setting {
        LiveSetting::Effort(level) => ("/effort/level", json!(level)),
        LiveSetting::Fast(next) => ("/fast_mode", json!(next)),
    };
    let report = wait(request.timeout, || {
        let report = record(request.provider_session, sent_at)?;
        match report.pointer(at) {
            Some(seen) if *seen == written => Ok(report),
            seen => Err(format!("{at} 불일치: `{seen:?}`")),
        }
    })
    .map_err(SettingError::Unconfirmed)?;
    let model = report["model"]["id"].as_str().unwrap_or_default();
    let path: &[&str] = match applied.setting {
        LiveSetting::Effort(_) => &["modelSettings", model, "effortLevel"],
        LiveSetting::Fast(_) => &["fastMode"],
    };
    let written = Some(written).filter(|written| *written != false);
    if let Err(error) = shared.and_then(|shared| restore(shared, path, written)) {
        tracing::warn!(%error, logical, "shared Claude settings not restored");
        applied.note = " 이 컴퓨터의 Claude 기본값은 되돌리지 못했습니다.".into();
    }
    if was != model && !was.is_empty() && !model.is_empty() {
        applied.note += &format!(" 모델이 바뀌었습니다: `{model}`.");
    }
    Ok(applied)
}

fn shared_settings(nonce: &str) -> Result<(Value, PathBuf), String> {
    let root = execution_context("claude", nonce)?.provider_root;
    let file = (root.ok_or("Claude 홈 없음")?).with_file_name("settings.json");
    Ok((read_json(&file)?, file))
}

fn restore((old, file): (Value, PathBuf), at: &[&str], set: Option<Value>) -> Result<(), String> {
    let cell = |cells: &Value| at.iter().try_fold(cells, |at, key| at.get(key)).cloned();
    let mut old = cell(&old);
    if old == set {
        return Ok(());
    }
    let Ok(mut now) = wait(Duration::from_secs(1), || {
        let now = read_json(&file)?;
        let own = cell(&now) == set;
        own.then_some(now).ok_or(String::new())
    }) else {
        return read_json(&file).map(drop);
    };
    for (depth, key) in at.iter().enumerate().rev() {
        let parent = at[..depth].iter().fold(&mut now, |at, key| &mut at[*key]);
        match old.take() {
            Some(old) => parent[*key] = old,
            None => drop(parent.as_object_mut().and_then(|cells| cells.remove(*key))),
        }
        if *parent != json!({}) {
            break;
        }
    }
    atomic_replace_preserving_permissions(&file, &format!("{now:#}"))
}

fn read_json(file: &Path) -> Result<Value, String> {
    let bytes = match std::fs::read(file) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => b"{}".to_vec(),
        read => read.map_err(|error| error.to_string())?,
    };
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

fn seconds(at: SystemTime) -> Result<f64, String> {
    let since = at.duration_since(UNIX_EPOCH);
    since
        .map(|since| since.as_secs_f64())
        .map_err(|error| error.to_string())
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

const BUSY: &str = "앞 작업이 아직 끝나지 않아 입력 준비를 확인하지 못했습니다";

pub(super) fn ready_pane(pane: &dyn HostedRun, logical: &str) -> Result<(), String> {
    (pane.rests() && readiness::control_ready(logical, Some(pane.nonce())))
        .then_some(())
        .ok_or_else(|| BUSY.into())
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
