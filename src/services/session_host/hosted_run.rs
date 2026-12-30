use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use super::HostedMutation;
use super::model::{
    HostError, HostKey, HostLiveness, HostMutation, HostStatusObservation, InterruptOutcome,
    LiveSetting, Osc7501Record, Osc7501State, SettingApplied, SettingError, SettingRequest,
    SubmitAck,
};
use super::registry::CoreExecution;
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::domain::provider::ProviderKind;
use crate::services::claude_tui::host_input::{
    EMPTY_COMPOSER_KEYS, HostedPane, InputRefusal, InputRun, StopCause, past_completion,
};
#[cfg(unix)]
use crate::services::claude_tui::input::compact::{self, Outcome};
use crate::services::claude_tui::session::atomic_replace_preserving_permissions;
use crate::services::claude_tui::{composer_lock, hook_bundle::statusline, readiness};
use crate::services::codex_tui::signal::CodexPane;
use crate::services::tui_prompt_dedupe::binding_context::execution_context;

pub trait HostedRun: CodexPane {
    fn rests(&self) -> bool;
    fn reported(&self) -> Option<Osc7501State> {
        None
    }
    fn ended(&self) -> bool;
    fn cancel_wait(&self) -> Duration;
    fn pin_cancel(&self, wait: Duration) -> bool;
    fn drop_pin(&self);
    #[cfg(unix)]
    fn interrupt(
        &self,
        until: Option<Instant>,
        aborted: &dyn Fn() -> Option<bool>,
    ) -> Result<(HostMutation, usize), HostError>;
    fn enter(&self, command: &str) -> InputRun;
    #[cfg(unix)]
    fn compact(&self, claude: bool, logical: &str, current: &compact::BoundCheck<'_>) -> Outcome;
}

pub fn of(record: &HostedExecution) -> Option<Box<dyn HostedRun>> {
    Some(Box::new(CoreExecution::of(record)?))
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

    fn waiting_for_choice(&self, followup: bool) -> bool {
        self.choice_pending(followup)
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
    fn nonce(&self) -> &str {
        self.execution_nonce()
    }

    fn blocked_on(&self) -> Result<Option<Osc7501Record>, HostError> {
        match self.host().observe_status(self.session()) {
            HostStatusObservation::Unavailable(error) => Err(error),
            HostStatusObservation::Reported(now) if now.state == Osc7501State::Blocked => {
                Ok(Some(now))
            }
            _ => Ok(None),
        }
    }
}

impl HostedRun for CoreExecution {
    fn rests(&self) -> bool {
        self.rests()
    }

    fn reported(&self) -> Option<Osc7501State> {
        match self.host().observe_status(self.session()) {
            HostStatusObservation::Reported(now) => Some(now.state),
            _ => None,
        }
    }

    fn ended(&self) -> bool {
        self.gone()
    }

    fn cancel_wait(&self) -> Duration {
        super::host_action_gate::CORE_MUTATION_WAIT
    }

    fn pin_cancel(&self, wait: Duration) -> bool {
        let mut pinned = self.cancel_pin.lock();
        *pinned = None;
        *pinned = self.permit(HostedMutation::Cancel(wait)).ok();
        pinned.is_some()
    }

    fn drop_pin(&self) {
        self.cancel_pin.lock().take();
    }

    #[cfg(unix)]
    fn interrupt(
        &self,
        until: Option<Instant>,
        aborted: &dyn Fn() -> Option<bool>,
    ) -> Result<(HostMutation, usize), HostError> {
        use crate::services::tui_input::writer_lease;
        let Some(end) = until.filter(|_| self.session().kind == super::HostKind::HerdrCore) else {
            let mutation = match CoreExecution::interrupt(self)? {
                InterruptOutcome::Refused(why) => HostMutation::Refused(why),
                InterruptOutcome::Indeterminate(why) => HostMutation::Indeterminate(why),
                _ => HostMutation::Confirmed,
            };
            return Ok((mutation, 0));
        };
        let _pin = self.cancel_pin.lock().take().ok_or(HostError::Timeout)?;
        let left = || end.saturating_duration_since(Instant::now());
        let host = self.host();
        let send = |command| host.codex_stop_input(self.session(), command, left());
        let before = self.command_count();
        if aborted() != Some(false) || left().is_zero() {
            return Err(HostError::Timeout);
        }
        let esc = send(false)?;
        let ready = || match aborted() {
            None => Ok(false),
            Some(true) if self.rests() => Ok(true),
            _ => Err(()),
        };
        if esc != HostMutation::Confirmed || wait(left(), ready) != Ok(true) {
            return Ok((esc, 0));
        }
        let sent = writer_lease::content(self.session().kind.as_str(), &self.writer(), || {
            Ok(self.rests()
                && aborted() == Some(true)
                && !left().is_zero()
                && send(true) == Ok(HostMutation::Confirmed))
        });
        let Some(n) = before.filter(|n| *n > 0 && sent == Ok(true)) else {
            return Ok((esc, 0));
        };
        let stopped = wait(left().min(Duration::from_millis(500)), || {
            match self.command_count() {
                Some(0) => Ok(n),
                Some(remaining) => Err(n.saturating_sub(remaining)),
                None => Ok(0),
            }
        });
        Ok((esc, stopped.unwrap_or_else(|partial| partial)))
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
        Ok(HostMutation::Refused(super::model::HostRefusal::WaitingForChoice)) => {
            InputRun::Refused(InputRefusal::Waits(readiness::WaitCause::Dialog))
        }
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
    use crate::services::tui_input::locks::KeyedMutexTable;
    static SETTINGS: KeyedMutexTable = KeyedMutexTable::new();

    let root = execution_context("claude", pane.nonce())?.provider_root;
    let file = root
        .ok_or_else(|| "Claude 홈 없음".to_owned())?
        .with_file_name("settings.json");
    let file = file.canonicalize().unwrap_or(file);
    SETTINGS.with_lock(&file.to_string_lossy(), || {
        apply_locked(pane, request, acquire_idle, &file)
    })
}

fn apply_locked<G>(
    pane: &dyn HostedRun,
    request: &SettingRequest<'_>,
    acquire_idle: impl Fn() -> Option<G>,
    file: &Path,
) -> Result<SettingApplied, SettingError> {
    let logical = request.logical_key;
    let (mut applied, sent_at, was, shared, sent) = wait::<_, String>(request.timeout, || {
        let proof = ready_pane(pane, logical)?;
        let _transition = acquire_idle().ok_or(BUSY)?;
        composer_lock::try_with_composer_mutation_lock(logical, || {
            let before = record(request.provider_session, 0.0).unwrap_or_default();
            let was = before["model"]["id"].as_str().unwrap_or("").to_owned();
            let mut relaunch = None;
            let (setting, command) = match request.setting {
                LiveSetting::Effort(level) => {
                    let current = before["effort"]["level"].as_str() == Some(level)
                        && before["written_at"]
                            .as_f64()
                            .is_some_and(|at| at > proof.effort_sent_at());
                    let command = (!current).then(|| format!("/effort {level}"));
                    (request.setting, command)
                }
                LiveSetting::Fast(desired) => {
                    let fast = before["fast_mode"]
                        .as_bool()
                        .ok_or("현재 빠른 모드 설정을 확인하지 못했어요")?;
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
            let shared = if command.is_some() {
                match read_json(file) {
                    Ok(shared) => shared,
                    Err(error) => return Ok(Err(SettingError::NotSent(error))),
                }
            } else {
                Value::Null
            };
            let sent_at = seconds(SystemTime::now())?;
            let sent = command.map_or(Ok(()), |command| {
                let run = pane.enter(&command);
                let why = match run.unsent() {
                    true => SettingError::NotSent,
                    false => {
                        if let LiveSetting::Effort(_) = setting {
                            proof.note_effort_sent(sent_at);
                        }
                        SettingError::Unconfirmed
                    }
                };
                run.into_legacy().map_err(why)
            });
            Ok(Ok((applied, sent_at, was, shared, sent)))
        })
        .ok_or(BUSY)?
    })??;
    if let Err(SettingError::NotSent(reason)) = sent {
        return Err(SettingError::NotSent(reason));
    }
    if !applied.changed {
        return Ok(applied);
    }
    let (at, written) = match applied.setting {
        LiveSetting::Effort(level) => ("/effort/level", json!(level)),
        LiveSetting::Fast(next) => ("/fast_mode", json!(next)),
    };
    let report = sent.and_then(|()| {
        wait(request.timeout, || {
            let report = record(request.provider_session, sent_at)?;
            match report.pointer(at) {
                Some(seen) if *seen == written => Ok(report),
                _ => Err("현재 설정이 요청한 값과 달라요".into()),
            }
        })
        .map_err(SettingError::Unconfirmed)
    });
    let model = report
        .as_ref()
        .ok()
        .and_then(|value| value["model"]["id"].as_str())
        .filter(|id| !id.is_empty())
        .unwrap_or(&was);
    if let Err(error) = restore(shared, file, model, written) {
        tracing::warn!(%error, logical, "shared Claude settings not restored");
        applied.note = " 이 컴퓨터의 Claude 기본값은 되돌리지 못했어요.".into();
    }
    if let Err(error) = &report {
        return Err(SettingError::Unconfirmed(format!(
            "{error}{}",
            applied.note
        )));
    }
    if was != model && !was.is_empty() && !model.is_empty() {
        applied.note += &format!(" 모델이 `{model}`로 바뀌었어요.");
    }
    Ok(applied)
}

fn restore(old: Value, file: &Path, model: &str, written: Value) -> Result<(), String> {
    let snapshot;
    let effort;
    let at: &[&str] = if written.is_boolean() {
        &["fastMode"]
    } else {
        let model = if model.is_empty() {
            snapshot = read_json(file)?;
            let mut changed = snapshot["modelSettings"]
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(id, values)| {
                    values["effortLevel"] == written
                        && old["modelSettings"][id.as_str()]["effortLevel"] != written
                });
            let Some((id, _)) = changed.next() else {
                return Ok(());
            };
            if changed.next().is_some() {
                return Err("어떤 Claude 모델의 설정이 바뀌었는지 확인하지 못했어요.".into());
            }
            id.as_str()
        } else {
            model
        };
        effort = ["modelSettings", model, "effortLevel"];
        &effort
    };
    let cell = |cells: &Value| at.iter().try_fold(cells, |at, key| at.get(key)).cloned();
    let mut old = cell(&old);
    if old.as_ref() == Some(&written) && written != false {
        return Ok(());
    }
    let Ok(mut now) = wait(Duration::from_secs(1), || {
        let now = read_json(file)?;
        let value = cell(&now);
        let own = value.as_ref() == Some(&written) || (written == false && value.is_none());
        own.then_some(now).ok_or(String::new())
    }) else {
        return read_json(file).map(drop);
    };
    if cell(&now) == old {
        return Ok(());
    }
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
    atomic_replace_preserving_permissions(file, &format!("{now:#}"))
}

fn read_json(file: &Path) -> Result<Value, String> {
    let bytes = match std::fs::read(file) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => b"{}".to_vec(),
        read => read.map_err(|error| error.to_string())?,
    };
    let value: Value = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    value
        .is_object()
        .then_some(value)
        .ok_or_else(|| "Claude 설정 형식이 올바르지 않아요.".into())
}

fn seconds(at: SystemTime) -> Result<f64, String> {
    let since = at.duration_since(UNIX_EPOCH);
    since
        .map(|since| since.as_secs_f64())
        .map_err(|error| error.to_string())
}

fn wait<T, E>(timeout: Duration, mut observe: impl FnMut() -> Result<T, E>) -> Result<T, E> {
    let deadline = Instant::now() + timeout;
    loop {
        let reason = match observe() {
            Ok(value) => return Ok(value),
            Err(reason) => reason,
        };
        if Instant::now() >= deadline {
            return Err(reason);
        }
        std::thread::sleep(
            Duration::from_millis(50).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

const BUSY: &str = "앞 작업이 아직 끝나지 않아 입력 준비를 확인하지 못했어요";

pub(super) fn ready_pane(pane: &dyn HostedRun, logical: &str) -> Result<readiness::Proof, String> {
    if !pane.rests() {
        return Err(BUSY.into());
    }
    readiness::control_proof(logical, Some(pane.nonce())).ok_or_else(|| BUSY.into())
}

fn record(session: &str, after: f64) -> Result<Value, String> {
    let path = statusline::record_path(&statusline::record_dir(), session);
    let bytes = std::fs::read(path).map_err(|_| "세션 기록을 읽지 못했어요")?;
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| "세션 기록 형식을 확인하지 못했어요")?;
    if value["session_id"].as_str() != Some(session) {
        return Err("다른 세션의 기록이에요".into());
    }
    if !value["written_at"].as_f64().is_some_and(|at| at > after) {
        return Err("아직 새 세션 기록이 없어요".into());
    }
    Ok(value)
}
