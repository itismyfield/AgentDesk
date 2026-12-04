//! Input placement preserves router fences ahead of fresh writer admission.

use super::*;

pub mod fallback_route;
#[cfg(any(test, feature = "test-support"))]
pub use fallback_route::{BEFORE_PLAN, ENTERED};

pub(super) async fn route(pool: &PgPool, ctx: &IntakeRouterContext<'_>) -> IntakeRouterDecision {
    if let Some(decision) = fallback_route::route(pool, ctx).await {
        return decision;
    }
    // The actual Discord destination decides O ownership, never the policy channel.
    match intake_route::classify_text_input_placement(ctx.provider, ctx.channel_id).await {
        Err(reason) => IntakeRouterDecision::Blocked {
            reason: IntakeBlockedReason::Transient(reason),
        },
        Ok(IntakeRoute::Unselected) => route_intake(pool, ctx).await,
        Ok(IntakeRoute::Hold(detail)) => required_block(detail),
        Ok(IntakeRoute::Gateway) => match route_intake(pool, ctx).await {
            IntakeRouterDecision::DeferredOpenRoute {
                target_instance_id, ..
            } if target_instance_id != ctx.leader_instance_id => required_block(format!(
                "O channel has an open route on {target_instance_id}, off its gateway"
            )),
            decision => decision,
        },
    }
}

impl IntakeBlockedReason {
    pub fn postgres(stage: &'static str, error: sqlx::Error) -> Self {
        if crate::db::retryable_pg_read(&error) {
            tracing::warn!(stage, %error, "intake Postgres observation unavailable");
            Self::Transient(TransientIntake::Postgres(stage))
        } else {
            Self::RoutingDependencyFailed {
                detail: format!("{stage}: {error}"),
            }
        }
    }
}
