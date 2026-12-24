use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::herdr_gate::HerdrTarget;
use super::model::{
    HostError, HostKind, HostLiveness, HostSessionRef, LiveSetting, SettingApplied, SettingRequest,
};
use super::traits::InteractiveSessionHost;
use crate::services::claude_tui::{
    composer_lock, hook_bundle::statusline, host_input, input, readiness,
};

impl InteractiveSessionHost for HerdrTarget {
    fn kind(&self) -> HostKind {
        HostKind::Herdr
    }

    fn liveness(&self, _: HostSessionRef<'_>) -> HostLiveness {
        match self.provider_absent() {
            Ok(absent) => (!absent).into(),
            Err(_) => HostLiveness::ProbeError,
        }
    }

    fn apply_setting(
        &self,
        _: HostSessionRef<'_>,
        request: &SettingRequest<'_>,
    ) -> Result<SettingApplied, HostError> {
        let asked_at = seconds(request.asked_at)?;
        let applied = || {
            wait(request.timeout, || ready_pane(self, request.logical_key))?;
            composer_lock::with_composer_mutation_lock(request.logical_key, || {
                (request.current)()?;
                ready_pane(self, request.logical_key)?;
                let applied = match request.setting {
                    LiveSetting::Effort(level) => effort(self, request, asked_at, level),
                    LiveSetting::Fast(desired) => fast(self, request, asked_at, desired),
                }?;
                (request.current)().map_err(|why| format!("적용 미확인: {why}"))?;
                Ok(applied)
            })
        };
        applied().map_err(HostError::Protocol)
    }
}

fn seconds(at: SystemTime) -> Result<f64, HostError> {
    let since = at.duration_since(UNIX_EPOCH);
    let since = since.map_err(|error| HostError::Protocol(error.to_string()))?;
    Ok(since.as_secs_f64())
}

fn effort(
    pane: &HerdrTarget,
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
    pane: &HerdrTarget,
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
    let sent_at = seconds(SystemTime::now()).map_err(|error| format!("{error:?}"))?;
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

fn ready_pane(pane: &HerdrTarget, logical: &str) -> Result<(), String> {
    readiness::control_ready(logical, Some(pane.execution_nonce()))
        .then_some(())
        .ok_or("pane ready 대기 시간 초과".into())
}

fn submit(
    pane: &HerdrTarget,
    timeout: Duration,
    command: &str,
    applied: impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    host_input::run_herdr(pane, &input::TuiInputAction::command(command), None)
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
