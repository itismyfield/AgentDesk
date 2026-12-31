use super::*;

pub mod fallback_route;

#[cfg(any(test, feature = "test-support"))]
pub async fn route(pool: &PgPool, ctx: &IntakeRouterContext<'_>) -> IntakeRouterDecision {
    if let Err(reason) = fallback_route::check_attached(pool, ctx.channel_id).await {
        return IntakeRouterDecision::Blocked { reason };
    }
    let id = owner_record::OwnerIdentity::new(ctx.provider, ctx.channel_id);
    match fallback_route::prepare_input(
        pool,
        &id,
        ctx.policy_channel_id,
        ctx.leader_instance_id,
        ctx.mode,
    )
    .await
    {
        Ok(prepared) => route_prepared(pool, ctx, prepared).await,
        Err(reason) => IntakeRouterDecision::Blocked { reason },
    }
}

pub async fn route_prepared(
    pool: &PgPool,
    ctx: &IntakeRouterContext<'_>,
    prepared: Option<Box<fallback_route::Prepared>>,
) -> IntakeRouterDecision {
    if let Err(reason) = fallback_route::check_attached(pool, ctx.channel_id).await {
        return IntakeRouterDecision::Blocked { reason };
    }
    if let Some(prepared) = prepared {
        return fallback_route::switch(pool, ctx, *prepared)
            .await
            .unwrap_or_else(|error| IntakeRouterDecision::Blocked {
                reason: IntakeBlockedReason::postgres("input fallback", error),
            });
    }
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
