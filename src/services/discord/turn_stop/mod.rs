use super::*;
use crate::services::provider::cancel_token_cleanup::executor::{
    CleanupOutcome, CleanupRequest, TmuxCleanupIntent,
};

pub mod claude_stop_delivery;
mod claude_stop_foreground;
pub mod claude_stop_identity;
pub mod claude_stop_pane;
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
mod pid_exit;
mod process_backend_cancel;
pub mod process_table;
pub mod stop_host;

use interrupt_policy::ProviderTurnInterruptOutcome;
use pid_exit::wait_for_pid_exit;
use process_backend_cancel::{
    hard_stop_unresponsive_process_backend_turn, interrupt_process_backend_turn,
};
use stop_host::{StopOutcome, StopTarget};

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

const PROVIDER_HARD_STOP_GRACE: Duration = Duration::from_millis(1500);

pub fn observed_stop_text(sent: bool) -> &'static str {
    if sent {
        "중단 요청을 전달했어요. 같은 작업의 종료 기록을 기다려요."
    } else {
        "중단 미확인: 중단 키 전달을 확인하지 못했습니다. 현재 턴과 실행 상태를 유지합니다."
    }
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
    let interrupt_outcome = match target {
        StopTarget::Process => {
            interrupt_process_backend_turn(provider, token.child_pid_value(), reason)
        }
        StopTarget::Refused { name, refusal } => {
            tracing::warn!(
                %name,
                ?refusal,
                provider = provider.as_str(),
                reason,
                "stop interrupt refused: no owned execution target"
            );
            stop_host::not_sent()
        }
    };
    let cleanup = cancel_active_token_on(Some(target), token, cleanup_policy, reason);
    if matches!(target, StopTarget::Process) && !cleanup_policy.should_cleanup_tmux() {
        hard_stop_unresponsive_process_backend_turn(provider, token, &interrupt_outcome, reason)
            .await;
    }
    StopOutcome {
        termination_recorded: cleanup.termination_confirmed(),
        settlement: target.settlement(cleanup.host_refused),
    }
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
    use super::response_sanitizer::sanitize_hidden_context_and_strip_chrome;
    use crate::services::tui_o::store::restart_notice::INCOMPLETE_RESPONSE_NOTICE;

    let cleaned = sanitize_hidden_context_and_strip_chrome(saved_response.trim());
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        return INCOMPLETE_RESPONSE_NOTICE.to_owned();
    }
    let formatted = format_for_discord(cleaned);
    format!("{formatted}\n\n{INCOMPLETE_RESPONSE_NOTICE}")
}

#[cfg(any(test, feature = "test-support"))]
pub static SIGINT_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(super) mod tests;
