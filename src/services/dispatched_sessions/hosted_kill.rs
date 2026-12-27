use std::sync::Arc;

use futures::FutureExt;
use futures::future::BoxFuture;
use sqlx::PgPool;

use crate::domain::tmux_cleanup::TmuxCleanupPolicy;
use crate::services::discord::health::health_port::QueueCancelPort;
use crate::services::queue::schedule_post_cancel_queue_drain;
use crate::services::turn_cancel_finalizer::{
    FinalizeTurnCancelRequest, TurnCancelCorrelation, finalize_turn_cancel,
};
use crate::services::turn_lifecycle::{TurnLifecycleTarget, cleanup_policy_observability_surface};
use crate::services::turn_orchestrator::{Released, RetiredExclusion};

pub(super) const HOSTED_TERMINATE: &str = "hosted-terminate";

pub(super) struct HostedKillEffects<R> {
    pub(super) failed: Option<String>,
    pub(super) inflight_cleared: bool,
    pub(super) queued_remaining: Option<usize>,
    release: Option<(Arc<R>, TurnLifecycleTarget)>,
}

pub(super) async fn hosted_force_kill_effects<R>(
    exclusion: &RetiredExclusion,
    registry: Arc<R>,
    pool: PgPool,
    session_key: String,
    reason: String,
) -> HostedKillEffects<R> {
    let failed = match exclusion.disconnect_session_keeping_provider(&pool).await {
        Ok(true) => None,
        Ok(false) => Some("session row moved on".into()),
        Err(error) => Some(error),
    };
    let inflight_cleared = exclusion.settled_turn().is_some();
    let turn_id = exclusion.settled_turn().and_then(|t| t.turn_nonce());
    finalize_turn_cancel(FinalizeTurnCancelRequest {
        correlation: TurnCancelCorrelation {
            provider: Some(exclusion.provider().clone()),
            channel_id: Some(exclusion.channel()),
            session_key: Some(session_key),
            turn_id: turn_id.map(str::to_string),
        },
        reason,
        surface: cleanup_policy_observability_surface(TmuxCleanupPolicy::CleanupSession {
            termination_reason_code: None,
        })
        .into(),
        lifecycle_path: HOSTED_TERMINATE.into(),
        tmux_killed: false,
        inflight_cleared,
        queue_depth: None,
        queue_preserved: Some(true),
        termination_recorded: true,
        completed_at: chrono::Utc::now(),
    });
    let release = failed.is_none().then(|| {
        let target = TurnLifecycleTarget {
            provider: Some(exclusion.provider().clone()),
            channel_id: Some(exclusion.channel()),
            tmux_name: String::new(),
        };
        (registry, target)
    });
    HostedKillEffects {
        failed,
        inflight_cleared,
        queued_remaining: None,
        release,
    }
}

impl<R: QueueCancelPort + 'static> Released for HostedKillEffects<R> {
    fn released(mut self) -> BoxFuture<'static, Self> {
        async move {
            #[cfg(any(test, feature = "test-support"))]
            crate::services::dispatched_sessions::hosted_probe_tests::run_before_released_probe()
                .await;
            let Some((registry, target)) = self.release.take() else {
                return self;
            };
            let reason = "force_kill_hosted_session";
            self.queued_remaining =
                schedule_post_cancel_queue_drain(Some(&registry), &target, reason).await;
            self
        }
        .boxed()
    }
}
