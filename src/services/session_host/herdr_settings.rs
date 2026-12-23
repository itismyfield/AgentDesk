//! A setting typed into a recorded Claude pane, confirmed by the provider's own fresh statusline.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::herdr_gate::HerdrTarget;
use super::model::{
    HostError, HostKind, HostLiveness, HostPresence, HostSessionRef, LiveSetting, SettingApplied,
    SettingRequest,
};
use super::traits::InteractiveSessionHost;
use crate::services::claude_tui::{composer_lock, hook_bundle::statusline, host_input, input};
use crate::services::tmux_common as tc;

impl InteractiveSessionHost for HerdrTarget {
    fn kind(&self) -> HostKind {
        HostKind::Herdr
    }

    fn presence(&self, _: HostSessionRef<'_>) -> HostPresence {
        match self.present() {
            true => HostPresence::Present,
            false => HostPresence::ProbeFailed,
        }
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
            wait(request.timeout, || ready_pane(self))?;
            composer_lock::with_composer_mutation_lock(request.logical_key, || {
                (request.current)()?;
                if !ready(&screen(self)?) {
                    return Err("준비 상태가 바뀌었습니다".into());
                }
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
    submit(pane, request.timeout, format!("/effort {level}"), || {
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
    submit(pane, request.timeout, command, || {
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

/// The pane's last 80 rows, or why Herdr's reply was refused.
fn screen(pane: &HerdrTarget) -> Result<String, String> {
    pane.capture_checked(-80)
        .map_err(|why| format!("pane 읽기 실패: {why:?}"))
}

/// Ok once the pane shows a ready composer under no dialog.
fn ready_pane(pane: &HerdrTarget) -> Result<(), String> {
    ready(&screen(pane)?)
        .then_some(())
        .ok_or("pane ready 대기 시간 초과".into())
}

fn ready(capture: &str) -> bool {
    !tc::tmux_capture_indicates_claude_tui_interactive_modal(capture)
        && input::final_prompt_ready(&input::prompt_readiness_snapshot_from_capture(
            Some(capture),
            true,
        ))
}

fn close_after(pane: &HerdrTarget, timeout: Duration, reason: String) -> String {
    let modal = tc::tmux_capture_indicates_claude_tui_interactive_modal;
    let closed = if screen(pane).map_or(true, |c| modal(&c)) {
        host_input::run_herdr(pane, &[input::TuiInputAction::Escape], None).into_legacy()
    } else {
        Ok(())
    };
    match closed.and_then(|()| wait(timeout, || ready_pane(pane))) {
        Ok(()) => reason,
        Err(why) => format!("{reason} (확인 창이 남았을 수 있음: {why})"),
    }
}

fn submit(
    pane: &HerdrTarget,
    timeout: Duration,
    command: String,
    applied: impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    use input::TuiInputAction::{Enter, Literal};
    host_input::run_herdr(pane, &[Literal(command), Enter], None)
        .into_legacy()
        .and_then(|()| wait(timeout, applied))
        .map_err(|reason| close_after(pane, timeout, reason))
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
