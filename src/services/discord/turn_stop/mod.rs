use super::*;
use crate::domain::lifecycle::InflightRestartMode;
use crate::services::provider::cancel_token_cleanup::executor::{
    CleanupOutcome, CleanupRequest, TmuxCleanupIntent,
};
use crate::services::session_host::{self, HostKind, HostSessionRef, host_for};

pub mod claude_stop_delivery;
mod claude_stop_foreground;
pub mod claude_stop_identity;
pub mod claude_stop_pane;
mod native_stop;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod native_stop_probe_test_support;
pub use native_stop::NativeStop;
#[cfg(unix)]
pub mod codex_stop_delivery;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod codex_stop_delivery_hook_test_support;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod codex_stop_delivery_test_support;
mod interrupt_policy;
pub mod judged_stop;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod judged_stop_test_support;
mod owned_input_stop;
mod pid_exit;
mod process_backend_cancel;
pub mod process_table;
pub mod session_stop;
pub mod stop_host;

use claude_stop_delivery::interrupt_claude_turn_session_preserving;
use interrupt_policy::*;
use pid_exit::wait_for_pid_exit;
use process_backend_cancel::{
    hard_stop_unresponsive_process_backend_turn, interrupt_process_backend_turn,
};
use process_table::{provider_cli_pid_in_tmux, send_sigint};
use stop_host::{LegacyTmuxName, StopOutcome, StopTarget};

pub(super) use session_stop::SessionStop;

#[cfg(unix)]
pub use codex_stop_delivery::herdr_marked;
#[cfg(any(test, feature = "test-support"))]
pub use judged_stop::begin_command_stop;
pub use judged_stop::{ChannelJudgement, ChannelStop, CommandStop, begin_user_stop, keeps_turn};

pub(super) use interrupt_policy::ANONYMOUS_TURN_BRIDGE_TEARDOWN_REASON;

#[cfg(unix)]
pub fn tmux_generation_file_mtime_ns(tmux_session_name: &str) -> i64 {
    crate::services::tmux_common::spawn_markers::read_generation_file_mtime_ns(tmux_session_name)
}

#[cfg(not(unix))]
pub fn tmux_generation_file_mtime_ns(_tmux_session_name: &str) -> i64 {
    0
}

use crate::domain::tmux_cleanup::TmuxCleanupPolicy;

const PROVIDER_INTERRUPT_SETTLE: Duration = Duration::from_millis(750);
const PROVIDER_HARD_STOP_GRACE: Duration = Duration::from_millis(1500);

fn tmux_ready_for_input_without_tui_pane(tmux_session_name: &str, provider: &ProviderKind) -> bool {
    let binding =
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(tmux_session_name);
    let runtime_kind = binding
        .as_ref()
        .map(|binding| binding.runtime_kind)
        .or_else(|| {
            crate::services::tmux_common::resolve_tmux_runtime_kind_marker(tmux_session_name)
        });
    if let Some(ready) = binding
        .as_ref()
        .and_then(|binding| {
            crate::services::tui_turn_state::runtime_binding_ready_for_input(
                provider, binding, true,
            )
        })
        .map(crate::services::tui_turn_state::TuiReadyState::is_ready)
    {
        return ready;
    }
    crate::services::provider::tmux_session_fallback_ready_for_input(
        tmux_session_name,
        provider,
        runtime_kind,
    )
    .is_some_and(crate::services::pane_readiness::FallbackPaneReadiness::is_ready)
}

async fn interrupt_session_on(
    target: &StopTarget,
    provider: &ProviderKind,
    reason: &str,
    observed_open: Arc<dyn Fn() -> bool + Send + Sync>,
) -> ProviderTurnInterruptOutcome {
    interrupt_observed_session_on(target, provider, reason, observed_open, None).await
}

async fn interrupt_owned_input_on(
    target: &StopTarget,
    reason: &str,
    observed_open: Arc<dyn Fn() -> bool + Send + Sync>,
    source: crate::services::tui_o::shadow::SourceBinding,
) -> ProviderTurnInterruptOutcome {
    interrupt_observed_session_on(
        target,
        &ProviderKind::Claude,
        reason,
        observed_open,
        Some(source),
    )
    .await
}

async fn interrupt_observed_session_on(
    target: &StopTarget,
    provider: &ProviderKind,
    reason: &str,
    observed_open: Arc<dyn Fn() -> bool + Send + Sync>,
    owned_source: Option<crate::services::tui_o::shadow::SourceBinding>,
) -> ProviderTurnInterruptOutcome {
    let Some(name) = target.legacy_name() else {
        return stop_host::not_sent();
    };
    if !observed_open() {
        return stop_host::not_sent();
    }
    if matches!(provider, ProviderKind::Claude) {
        if let Some(source) = owned_source {
            return claude_stop_delivery::interrupt_owned_claude_session(
                name.as_str().to_string(),
                reason,
                observed_open,
                source,
            )
            .await;
        }
        return claude_stop_delivery::interrupt_claude_session(
            None,
            Some(name.as_str().to_string()),
            reason,
            Some(observed_open),
            None,
        )
        .await;
    }
    let token = Arc::new(CancelToken::from_persisted_turn_nonce(None));
    token.bind_unmanaged_session_name(name.as_str());
    interrupt_on(target, provider, &token, reason).await
}

async fn interrupt_on(
    target: &StopTarget,
    provider: &ProviderKind,
    token: &Arc<CancelToken>,
    reason: &str,
) -> ProviderTurnInterruptOutcome {
    let tracked_child_pid = token.child_pid_value();
    let tmux_session_name = match target {
        StopTarget::Process => {
            return interrupt_process_backend_turn(provider, tracked_child_pid, reason);
        }
        StopTarget::LegacyTmux(name) => name.as_str(),
        _ => return stop_host::interrupt_unhosted(target, provider, token, reason).await,
    };
    let tmux_session = Some(tmux_session_name.to_string());
    let Some(plan) = provider_turn_interrupt_plan(provider) else {
        return ProviderTurnInterruptOutcome {
            tmux_session,
            sent_keys: false,
            fallback_sigint_pid: None,
            missing_tmux_session: false,
            sigint_target_missing: false,
        };
    };

    if matches!(provider, ProviderKind::Claude) {
        let _ = plan;
        return interrupt_claude_turn_session_preserving(token, tmux_session, reason).await;
    }

    let sent_keys = if plan.keys.is_empty() {
        true
    } else {
        let session_for_send = tmux_session_name.to_string();
        let keys = plan.keys.to_vec();
        let send_result = tokio::task::spawn_blocking(move || {
            session_host::TmuxHost.interrupt_keys(&session_for_send, &keys)
        })
        .await;

        match send_result {
            Ok(Ok(output)) if output.status.success() => true,
            Ok(Ok(output)) => {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                tracing::warn!(
                    "provider turn interrupt send-keys failed: provider={} session={} reason={} status={} stderr={}",
                    provider.as_str(),
                    tmux_session_name,
                    reason,
                    output.status,
                    stderr
                );
                false
            }
            Ok(Err(error)) => {
                tracing::warn!(
                    "provider turn interrupt send-keys error: provider={} session={} reason={} error={}",
                    provider.as_str(),
                    tmux_session_name,
                    reason,
                    error
                );
                false
            }
            Err(error) => {
                tracing::warn!(
                    "provider turn interrupt send-keys join error: provider={} session={} reason={} error={}",
                    provider.as_str(),
                    tmux_session_name,
                    reason,
                    error
                );
                false
            }
        }
    };

    if !sent_keys {
        return ProviderTurnInterruptOutcome {
            tmux_session,
            sent_keys,
            fallback_sigint_pid: None,
            missing_tmux_session: false,
            sigint_target_missing: false,
        };
    }

    let preinterrupt_session = tmux_session_name.to_string();
    let preinterrupt_provider = provider.clone();
    let early_provider_pid = tokio::task::spawn_blocking(move || {
        provider_cli_pid_in_tmux(
            &preinterrupt_session,
            &preinterrupt_provider,
            tracked_child_pid,
        )
    })
    .await
    .ok()
    .flatten();
    if let Some(pid) = early_provider_pid {
        wait_for_pid_exit(pid, PROVIDER_INTERRUPT_SETTLE).await;
    } else {
        tokio::time::sleep(PROVIDER_INTERRUPT_SETTLE).await;
    }

    let session_for_probe = tmux_session_name.to_string();
    let provider_for_probe = provider.clone();
    let probe = tokio::task::spawn_blocking(move || {
        let ready_for_input =
            tmux_ready_for_input_without_tui_pane(&session_for_probe, &provider_for_probe);
        let provider_pid =
            provider_cli_pid_in_tmux(&session_for_probe, &provider_for_probe, tracked_child_pid);
        (ready_for_input, provider_pid)
    })
    .await;

    let (ready_for_input, provider_pid) = match probe {
        Ok(values) => values,
        Err(error) => {
            tracing::warn!(
                "provider turn interrupt probe join error: provider={} session={} reason={} error={}",
                provider.as_str(),
                tmux_session_name,
                reason,
                error
            );
            (false, None)
        }
    };

    let resolved_sigint_pid =
        fallback_sigint_pid_for_provider(provider, ready_for_input, provider_pid);

    let suppress_claude_teardown_sigint = claude_teardown_sigint_suppressed(provider, reason);
    if suppress_claude_teardown_sigint && (resolved_sigint_pid.is_some() || !ready_for_input) {
        tracing::warn!(
            "provider turn interrupt SIGINT suppressed: provider={} session={} reason={} \
             detail=anonymous_preserve_session_teardown (claude SIGINT==process-kill on a busy TUI; \
             leaving live turn for watcher reconcile to avoid #3169 warm-followup session kill)",
            provider.as_str(),
            tmux_session_name,
            reason
        );
    }
    let fallback_sigint_pid = if suppress_claude_teardown_sigint {
        None
    } else {
        resolved_sigint_pid
    };

    let sigint_target_missing = if suppress_claude_teardown_sigint {
        false
    } else {
        interrupt_sigint_target_missing(
            provider,
            plan.keys.is_empty(),
            ready_for_input,
            fallback_sigint_pid,
        )
    };
    if sigint_target_missing {
        tracing::error!(
            "provider turn interrupt SIGINT target missing: provider={} session={} reason={} \
             detail=active_turn_without_provider_pid (PID lookup returned None; SIGINT not delivered) — escalating",
            provider.as_str(),
            tmux_session_name,
            reason
        );
    }

    if let Some(pid) = fallback_sigint_pid {
        if let Err(error) = send_sigint(pid) {
            tracing::warn!(
                "provider turn interrupt SIGINT fallback failed: provider={} session={} pid={} reason={} error={}",
                provider.as_str(),
                tmux_session_name,
                pid,
                reason,
                error
            );
        } else {
            tracing::info!(
                "provider turn interrupt SIGINT fallback sent: provider={} session={} pid={} reason={}",
                provider.as_str(),
                tmux_session_name,
                pid,
                reason
            );
        }
    }

    ProviderTurnInterruptOutcome {
        tmux_session,
        sent_keys,
        fallback_sigint_pid,
        missing_tmux_session: false,
        sigint_target_missing,
    }
}

pub fn bind_cancel_token_tmux_runtime(
    provider: &ProviderKind,
    token: &Arc<CancelToken>,
    tmux_session_name: &str,
    reason: &str,
) -> Option<u32> {
    bind_token_name(provider, token, tmux_session_name);
    if !super::host_liveness::local_tmux(tmux_session_name, None) {
        return None;
    }
    register_legacy_pid(provider, token, tmux_session_name, reason)
}

fn bind_judged_legacy(
    provider: &ProviderKind,
    token: &Arc<CancelToken>,
    name: &LegacyTmuxName,
    reason: &str,
) -> Option<u32> {
    bind_token_name(provider, token, name.as_str());
    register_legacy_pid(provider, token, name.as_str(), reason)
}

fn bind_token_name(provider: &ProviderKind, token: &CancelToken, tmux_session_name: &str) {
    if matches!(provider, ProviderKind::Claude) {
        token.bind_claude_tmux_session(tmux_session_name);
    } else {
        token.bind_unmanaged_session_name(tmux_session_name);
    }
}

fn register_legacy_pid(
    provider: &ProviderKind,
    token: &Arc<CancelToken>,
    tmux_session_name: &str,
    reason: &str,
) -> Option<u32> {
    let tracked_child_pid = token.child_pid_value();
    let provider_pid = provider_cli_pid_in_tmux(tmux_session_name, provider, tracked_child_pid);
    if let Some(pid) = provider_pid {
        token.store_child_pid_if_empty(pid);
        tracing::info!(
            "cancel token tmux runtime rebound: provider={} session={} pid={} reason={}",
            provider.as_str(),
            tmux_session_name,
            pid,
            reason
        );
    } else {
        tracing::warn!(
            "cancel token tmux runtime rebound without provider pid: provider={} session={} reason={}",
            provider.as_str(),
            tmux_session_name,
            reason
        );
    }
    provider_pid
}

pub async fn stop_active_turn(
    provider: &ProviderKind,
    token: &Arc<CancelToken>,
    cleanup_policy: TmuxCleanupPolicy,
    reason: &str,
) -> bool {
    stop_active_turn_with_outcome(provider, token, cleanup_policy, reason)
        .await
        .termination_recorded
}

pub async fn stop_active_turn_with_outcome(
    provider: &ProviderKind,
    token: &Arc<CancelToken>,
    cleanup_policy: TmuxCleanupPolicy,
    reason: &str,
) -> StopOutcome {
    let target = StopTarget::for_token(token);
    stop_active_turn_on(&target, provider, token, cleanup_policy, reason).await
}

pub async fn stop_approved_turn(
    provider: &ProviderKind,
    token: &Arc<CancelToken>,
    approved: Option<Option<&str>>,
    cleanup_policy: TmuxCleanupPolicy,
    reason: &str,
) -> bool {
    let target = StopTarget::judge(token.tmux_session_name(), approved);
    stop_active_turn_on(&target, provider, token, cleanup_policy, reason)
        .await
        .termination_recorded
}

pub async fn stop_active_turn_on(
    target: &StopTarget,
    provider: &ProviderKind,
    token: &Arc<CancelToken>,
    cleanup_policy: TmuxCleanupPolicy,
    reason: &str,
) -> StopOutcome {
    let interrupt_outcome = interrupt_on(target, provider, token, reason).await;
    let cleanup = cancel_active_token_on(Some(target), token, cleanup_policy, reason);
    let outcome = &interrupt_outcome;
    hard_stop_unresponsive_provider_cli_turn(
        provider,
        token,
        target,
        cleanup_policy,
        outcome,
        reason,
    )
    .await;
    StopOutcome {
        termination_recorded: cleanup.termination_confirmed(),
        settlement: target.settlement(cleanup.host_refused),
    }
}

async fn hard_stop_unresponsive_provider_cli_turn(
    provider: &ProviderKind,
    token: &Arc<CancelToken>,
    target: &StopTarget,
    cleanup_policy: TmuxCleanupPolicy,
    interrupt_outcome: &ProviderTurnInterruptOutcome,
    reason: &str,
) {
    if cleanup_policy.should_cleanup_tmux() || !target.reaches_legacy_host() {
        return;
    }

    let tmux_session_name = target.legacy_name().map(|name| name.as_str().to_string());
    let Some(tmux_session_name) = tmux_session_name else {
        hard_stop_unresponsive_process_backend_turn(provider, token, interrupt_outcome, reason)
            .await;
        return;
    };

    let effective_fallback_sigint_pid =
        if let Some(target_pid) = interrupt_outcome.fallback_sigint_pid {
            let exited = wait_for_pid_exit(target_pid, PROVIDER_HARD_STOP_GRACE).await;
            if exited { None } else { Some(target_pid) }
        } else {
            tokio::time::sleep(PROVIDER_HARD_STOP_GRACE).await;
            None
        };

    let tracked_child_pid = token.child_pid_value();
    let provider_for_probe = provider.clone();
    let session_for_probe = tmux_session_name.clone();
    let probe = tokio::task::spawn_blocking(move || {
        let pane_pid = host_for(HostKind::Tmux)
            .execution_pid(HostSessionRef::tmux(&session_for_probe))
            .ok()
            .flatten();
        let session_alive = pane_pid.is_some();
        let ready_for_input =
            tmux_ready_for_input_without_tui_pane(&session_for_probe, &provider_for_probe);
        let current_provider_pid =
            provider_cli_pid_in_tmux(&session_for_probe, &provider_for_probe, tracked_child_pid);
        (
            session_alive,
            ready_for_input,
            current_provider_pid,
            pane_pid,
        )
    })
    .await;

    let (session_alive, ready_for_input, current_provider_pid, pane_pid) = match probe {
        Ok(values) => values,
        Err(error) => {
            tracing::warn!(
                "provider hard-stop probe join error: provider={} session={} reason={} error={}",
                provider.as_str(),
                tmux_session_name,
                reason,
                error
            );
            (false, false, None, None)
        }
    };

    if interrupt_outcome.sigint_target_missing && session_alive && !ready_for_input {
        match current_provider_pid {
            Some(pid) if Some(pid) != pane_pid => {
                if let Err(error) = send_sigint(pid) {
                    tracing::warn!(
                        "provider hard-stop SIGINT re-delivery failed: provider={} session={} pid={} reason={} error={}",
                        provider.as_str(),
                        tmux_session_name,
                        pid,
                        reason,
                        error
                    );
                } else {
                    tracing::info!(
                        "provider hard-stop SIGINT re-delivered after missed interrupt target: provider={} session={} pid={} reason={}",
                        provider.as_str(),
                        tmux_session_name,
                        pid,
                        reason
                    );
                }
            }
            _ => {
                tracing::error!(
                    "provider hard-stop could not escalate missed SIGINT: provider={} session={} reason={} \
                     detail=no_live_non_pane_provider_pid (interrupt did not reach the turn)",
                    provider.as_str(),
                    tmux_session_name,
                    reason
                );
            }
        }
    }

    let Some(pid) = hard_stop_pid_for_unresponsive_provider(
        provider,
        cleanup_policy,
        session_alive,
        ready_for_input,
        current_provider_pid,
        effective_fallback_sigint_pid,
        pane_pid,
    ) else {
        return;
    };

    tracing::warn!(
        "provider turn did not stop after interrupt; killing provider pid: provider={} session={} pid={} reason={}",
        provider.as_str(),
        tmux_session_name,
        pid,
        reason
    );
    crate::services::process::kill_pid_tree(pid);
}

fn hard_stop_pid_for_unresponsive_provider(
    provider: &ProviderKind,
    cleanup_policy: TmuxCleanupPolicy,
    session_alive: bool,
    ready_for_input: bool,
    current_provider_pid: Option<u32>,
    previous_provider_pid: Option<u32>,
    pane_pid: Option<u32>,
) -> Option<u32> {
    if cleanup_policy.should_cleanup_tmux() || !session_alive || ready_for_input {
        return None;
    }

    if matches!(provider, ProviderKind::Claude) {
        return None;
    }

    let candidate = current_provider_pid.or(previous_provider_pid)?;

    if Some(candidate) == pane_pid {
        return None;
    }

    Some(candidate)
}

pub fn cancel_active_token(
    token: &Arc<CancelToken>,
    cleanup_policy: TmuxCleanupPolicy,
    reason: &str,
) -> bool {
    cancel_active_token_on(None, token, cleanup_policy, reason).termination_confirmed()
}

fn cancel_active_token_on(
    target: Option<&StopTarget>,
    token: &Arc<CancelToken>,
    cleanup_policy: TmuxCleanupPolicy,
    reason: &str,
) -> CleanupOutcome {
    let cleanup_policy = target.map_or(cleanup_policy, |target| {
        target.effective_policy(cleanup_policy)
    });
    token.set_restart_mode(cleanup_policy.preserves_inflight());
    let child_pid = token.child_pid_value();
    let has_tmux_session = target.map_or_else(
        || token.tmux_session_name().is_some(),
        |target| !matches!(target, StopTarget::Process),
    );
    if !has_tmux_session
        && cleanup_policy.should_cleanup_tmux()
        && let Some(pid) = child_pid
    {
        crate::services::session_backend::mark_process_sessions_stopped_by_pid(pid);
    }

    let (intent, termination_reason) = match cleanup_policy {
        TmuxCleanupPolicy::CleanupSession {
            termination_reason_code,
        } => (TmuxCleanupIntent::CleanupSession, termination_reason_code),
        TmuxCleanupPolicy::PreserveSession
        | TmuxCleanupPolicy::PreserveSessionAndInflight { .. } => {
            (TmuxCleanupIntent::PreserveSession, None)
        }
    };
    let request = CleanupRequest {
        cancel_source: reason.to_string(),
        intent,
        termination_reason,
        hard_stop_target: None,
    };
    match target {
        Some(target) => token.request_cleanup_expecting(request, target.expected_binding()),
        None => token.request_cleanup(request),
    }
}

#[cfg(unix)]
pub fn tmux_runtime_paths(tmux_session_name: &str) -> (String, String) {
    use crate::services::session_host::session_temp_path;
    (
        session_temp_path(tmux_session_name, "jsonl"),
        session_temp_path(tmux_session_name, "input"),
    )
}

#[cfg(not(unix))]
pub fn tmux_runtime_paths(tmux_session_name: &str) -> (String, String) {
    let tmp = std::env::temp_dir();
    (
        tmp.join(format!("agentdesk-{}.jsonl", tmux_session_name))
            .display()
            .to_string(),
        tmp.join(format!("agentdesk-{}.input", tmux_session_name))
            .display()
            .to_string(),
    )
}

pub fn stale_inflight_message(saved_response: &str) -> String {
    let cleaned = restart_saved_response_for_discord(saved_response);
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        "⚠️ AgentDesk가 재시작되어 진행 중이던 응답을 이어붙이지 못했습니다.".to_string()
    } else {
        let formatted = format_for_discord(cleaned);
        format!("{formatted}\n\n[Interrupted by restart]")
    }
}

pub(super) fn handoff_interrupted_message(
    restart_mode: InflightRestartMode,
    saved_response: &str,
) -> String {
    let cleaned = restart_saved_response_for_discord(saved_response);
    let cleaned = cleaned.trim();
    match restart_mode {
        InflightRestartMode::DrainRestart => {
            if cleaned.is_empty() {
                "⚠️ dcserver 재시작 중이던 turn을 다시 붙이지 못했습니다. 다음 메시지부터 새 turn으로 이어갑니다.".to_string()
            } else {
                let formatted = format_for_discord(cleaned);
                format!("{formatted}\n\n[Restart handoff incomplete]")
            }
        }
        InflightRestartMode::HotSwapHandoff => {
            if cleaned.is_empty() {
                "⚠️ 런타임 handoff 중 세션 재연결이 완료되지 않았습니다. 다음 메시지부터 새 turn으로 이어갑니다.".to_string()
            } else {
                let formatted = format_for_discord(cleaned);
                format!("{formatted}\n\n[Runtime handoff incomplete]")
            }
        }
    }
}

fn restart_saved_response_for_discord(saved_response: &str) -> String {
    crate::services::discord::response_sanitizer::sanitize_hidden_context_and_strip_chrome(
        saved_response.trim(),
    )
}

#[cfg(any(test, feature = "test-support"))]
pub static SIGINT_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(super) mod tests;
