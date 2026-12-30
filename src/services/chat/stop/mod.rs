use super::*;
use crate::services::provider::cancel_token_cleanup::executor::{
    CleanupOutcome, CleanupRequest, TmuxCleanupIntent,
};

pub mod claude_stop_delivery;
mod claude_stop_foreground;
pub mod claude_stop_identity;
#[cfg(unix)]
pub mod codex_stop_delivery;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod codex_stop_delivery_hook_test_support;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod codex_stop_delivery_test_support;
#[cfg(unix)]
mod codex_stop_verdict;
pub mod judged_stop;
pub mod stop_host;

use stop_host::{StopOutcome, StopTarget};

#[cfg(unix)]
pub use codex_stop_delivery::hosted_marked;
pub use judged_stop::{ChannelJudgement, ChannelStop, CommandStop, begin_user_stop, keeps_turn};

use crate::domain::tmux_cleanup::TmuxCleanupPolicy;

pub(in crate::services::chat) use notice::STOPPING_RESPONSE;
pub use notice::observed_stop_text;

mod notice {
    pub const STOPPING_RESPONSE: &str = "작업을 멈춰 달라고 요청했어요. 멈추면 알려 드릴게요.";

    pub fn observed_stop_text(sent: bool) -> &'static str {
        if sent {
            STOPPING_RESPONSE
        } else {
            "중단 미확인: 중단 키 전달을 확인하지 못했습니다. 현재 턴과 실행 상태를 유지합니다."
        }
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

pub async fn stop_active_turn_on(
    target: &StopTarget,
    provider: &ProviderKind,
    token: &Arc<CancelToken>,
    cleanup_policy: TmuxCleanupPolicy,
    reason: &str,
) -> StopOutcome {
    if let StopTarget::Refused { name, refusal } = target {
        tracing::warn!(
            %name,
            ?refusal,
            provider = provider.as_str(),
            reason,
            "stop interrupt refused: no owned execution target"
        );
    }
    let cleanup = cancel_active_token_on(Some(target), token, cleanup_policy, reason);
    StopOutcome {
        termination_recorded: cleanup.termination_confirmed(),
        settlement: target.settlement(cleanup.host_refused),
    }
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
    let (intent, termination_reason) = match cleanup_policy {
        TmuxCleanupPolicy::CleanupSession {
            termination_reason_code,
        } => (TmuxCleanupIntent::CleanupSession, termination_reason_code),
        TmuxCleanupPolicy::PreserveSession | TmuxCleanupPolicy::PreserveSessionForQueue => {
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
