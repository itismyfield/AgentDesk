use futures::FutureExt;
use futures::future::BoxFuture;
use sqlx::PgPool;

use crate::app_state::AppState;
use crate::db::dispatched_sessions::hosted_execution::http_force::herdr_execution;
use crate::db::dispatched_sessions::termination::ForceKillHosted;
use crate::domain::tmux_cleanup::TmuxCleanupPolicy;
use crate::services::discord::health::health_port::QueueCancelPort;
use crate::services::provider::ProviderKind;
use crate::services::queue::schedule_post_cancel_queue_drain;
use crate::services::turn_cancel_finalizer::{
    FinalizeTurnCancelRequest, TurnCancelCorrelation, finalize_turn_cancel,
};
use crate::services::turn_lifecycle::{TurnLifecycleTarget, cleanup_policy_observability_surface};
use crate::services::turn_orchestrator::{Expected, Released, RetiredExclusion};

pub(super) const HERDR_TERMINATE: &str = "herdr-terminate";

pub(super) struct HerdrKill<'a> {
    pub(super) hosted: Option<&'a ForceKillHosted>,
    pub(super) requested_key: &'a str,
    pub(super) provider: Option<&'a ProviderKind>,
    pub(super) channel_id: Option<&'a str>,
    pub(super) dispatch_id: Option<&'a str>,
    pub(super) pool: &'a PgPool,
}

pub(super) struct HerdrKillOutcome {
    pub(super) applied: bool,
    pub(super) result: &'static str,
    pub(super) detail: String,
    pub(super) error: Option<(bool, String)>,
    pub(super) inflight_cleared: bool,
    pub(super) queued_remaining: Option<usize>,
}

pub(super) async fn herdr_force_kill<R: crate::services::queue::CancelRegistry + 'static>(
    state: &AppState<R>,
    request: HerdrKill<'_>,
    reason: &str,
) -> Option<HerdrKillOutcome> {
    let hosted = request.hosted?;
    let record = herdr_execution(hosted.hosted.as_ref(), &hosted.identity)?;
    let provider = ProviderKind::from_str(&record.owner.provider)?;
    let named = request.provider;
    // Only a request that named the row's own primary reaches the terminate service.
    let chosen = hosted.session_key == request.requested_key
        && (request.channel_id).is_none_or(|c| c == record.owner.channel_id)
        && named.is_none_or(|named| named == &provider);
    if !chosen {
        return None;
    }
    let registry = state.health_registry.as_deref()?;
    #[cfg(any(test, feature = "test-support"))]
    super::herdr_probe_tests::run_before_selection_probe().await;
    let dispatch = request.dispatch_id.map(str::to_string);
    let input = KillInput {
        state: state.clone(),
        pool: request.pool.clone(),
        session_key: request.requested_key.to_string(),
        reason: reason.to_string(),
    };
    let expected = Expected {
        owner: record.owner,
        dispatch,
        captured_dispatch: true,
    };
    let bound = (hosted.session_key.clone(), record.execution_nonce, expected);
    let pool = request.pool.clone();
    let ((result, detail), effects) = registry
        .terminate_for_http(pool, bound, reason, {
            move |exclusion| herdr_force_kill_effects(exclusion, input).boxed()
        })
        .await;
    let error = match (&effects, result) {
        (None, "indeterminate") => Some((true, format!("herdr terminate {result}: {detail}"))),
        (None, _) => Some((false, format!("herdr terminate {result}: {detail}"))),
        (Some(effects), _) => effects.failed.as_ref().map(|step| {
            (
                true,
                format!("herdr terminate retired the execution; {step}"),
            )
        }),
    };
    Some(HerdrKillOutcome {
        applied: effects.is_some(),
        result,
        detail,
        error,
        inflight_cleared: effects
            .as_ref()
            .is_some_and(|effects| effects.inflight_cleared),
        queued_remaining: effects.and_then(|effects| effects.queued_remaining),
    })
}

struct KillInput<R> {
    state: AppState<R>,
    pool: PgPool,
    session_key: String,
    reason: String,
}

struct HerdrKillEffects<R> {
    failed: Option<String>,
    inflight_cleared: bool,
    queued_remaining: Option<usize>,
    release: Option<Release<R>>,
}

struct Release<R> {
    state: AppState<R>,
    target: TurnLifecycleTarget,
}

async fn herdr_force_kill_effects<R>(
    exclusion: &RetiredExclusion,
    input: KillInput<R>,
) -> HerdrKillEffects<R> {
    let KillInput {
        state,
        pool,
        session_key,
        reason,
    } = input;
    let steps = kill_steps(exclusion, &pool).await;
    let turn_id = exclusion.settled_turn().and_then(|t| t.turn_nonce());
    finalize_turn_cancel(FinalizeTurnCancelRequest {
        correlation: TurnCancelCorrelation {
            provider: Some(exclusion.provider().clone()),
            channel_id: Some(exclusion.channel()),
            dispatch_id: exclusion.dispatch().map(str::to_string),
            session_key: Some(session_key),
            turn_id: turn_id.map(str::to_string),
        },
        reason,
        surface: cleanup_policy_observability_surface(TmuxCleanupPolicy::CleanupSession {
            termination_reason_code: None,
        })
        .into(),
        lifecycle_path: HERDR_TERMINATE.into(),
        tmux_killed: false,
        inflight_cleared: exclusion.settled_turn().is_some(),
        queue_depth: None,
        queue_preserved: Some(true),
        termination_recorded: true,
        completed_at: chrono::Utc::now(),
    });
    let inflight_cleared = exclusion.settled_turn().is_some();
    if let Err(failed) = steps {
        return HerdrKillEffects {
            failed: Some(failed),
            inflight_cleared,
            queued_remaining: None,
            release: None,
        };
    }
    let target = TurnLifecycleTarget {
        provider: Some(exclusion.provider().clone()),
        channel_id: Some(exclusion.channel()),
        tmux_name: String::new(),
    };
    HerdrKillEffects {
        failed: None,
        inflight_cleared,
        queued_remaining: None,
        release: Some(Release { state, target }),
    }
}

async fn kill_steps(exclusion: &RetiredExclusion, pool: &PgPool) -> Result<(), String> {
    match exclusion.disconnect_session_keeping_provider(pool).await {
        Ok(true) => Ok(()),
        Ok(false) => Err("session row moved on".into()),
        Err(error) => Err(error),
    }
}

impl<R: QueueCancelPort + 'static> Released for HerdrKillEffects<R> {
    fn released(mut self) -> BoxFuture<'static, Self> {
        async move {
            #[cfg(any(test, feature = "test-support"))]
            crate::services::dispatched_sessions::herdr_probe_tests::run_before_released_probe()
                .await;
            let Some(Release { state, target }) = self.release.take() else {
                return self;
            };
            let registry = state.health_registry.as_ref();
            let reason = "force_kill_session_herdr";
            self.queued_remaining =
                schedule_post_cancel_queue_drain(registry, &target, reason).await;
            self
        }
        .boxed()
    }
}
