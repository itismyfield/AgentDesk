//! Enabled pilot/derived channels pick home or peer from shared PG; off never enters this path.
use crate::db::channel_custody_lock;
use crate::services::cluster::intake_router_hook::owner_record::{
    OwnerIdentity, adoption, cleanup, custody, fallback::Target, plan, snapshot,
};
use crate::services::{cluster::intake_router_hook::*, session_host};

/// `None` keeps the existing placement path: fallback off, out of scope, or an unadopted session.
pub(super) async fn route(
    pool: &PgPool,
    ctx: &IntakeRouterContext<'_>,
) -> Option<IntakeRouterDecision> {
    let id = OwnerIdentity::new(ctx.provider, ctx.channel_id);
    let fixed = match ctx
        .channel_id
        .parse()
        .ok()
        .and_then(|channel| intake_route::configured_home(ctx.provider, channel))
    {
        Some((policy, home, true)) => Some((policy, home)),
        Some((policy, home, false)) => match plan::channel_proof(pool, &id).await {
            Ok(Some(proof)) if proof["o_home"].is_string() => Some((policy, home)),
            Err(error) => {
                return Some(IntakeRouterDecision::Blocked {
                    reason: IntakeBlockedReason::postgres("O home history", error),
                });
            }
            _ => None,
        },
        None => None,
    };
    let policy = fixed.as_ref().map(|(parent, _)| parent.to_string());
    let policy = policy.as_deref().unwrap_or(ctx.policy_channel_id);
    let pair = match &fixed {
        Some((_, home)) => [home.clone(), ctx.leader_instance_id.into()],
        None => crate::services::cluster::input_fallback_config::current()
            .0
            .pair_for(ctx.channel_id, policy)?
            .clone(),
    };
    match switch(pool, ctx, &id, policy, pair, fixed.is_some()).await {
        Ok(decision) => decision,
        Err(error) => Some(IntakeRouterDecision::Blocked {
            reason: IntakeBlockedReason::postgres("input fallback", error),
        }),
    }
}

enum Adoption {
    Settled,
    Unadopted,
}

/// A live session without owner history is adopted only by its own Mac, from its own binding.
async fn adopt_local(
    pool: &PgPool,
    id: &OwnerIdentity,
    local: &str,
) -> Result<Adoption, sqlx::Error> {
    use crate::services::tui_prompt_dedupe::binding_context::{
        SpawnNonceMarker, observe_spawn_nonce_marker,
    };
    let mut tx = pool.begin().await?;
    let custody_wait = std::time::Instant::now();
    channel_custody_lock::lock(&mut tx, id).await?;
    tracing::debug!(
        provider = id.provider(),
        channel_id = id.raw_channel_id(),
        custody_wait_ms = custody_wait.elapsed().as_millis(),
        "fallback adoption custody acquired"
    );
    if owner_record::read_latest_owner_in_tx(&mut tx, id)
        .await?
        .is_some()
    {
        return Ok(Adoption::Settled);
    }
    let live: Vec<(String, String)> = sqlx::query_as("SELECT session_key,instance_id FROM sessions WHERE LOWER(BTRIM(provider))=$1 AND channel_id=$2 AND COALESCE(LOWER(BTRIM(status)),'') NOT IN ('disconnected','aborted')")
        .bind(id.provider()).bind(id.raw_channel_id()).fetch_all(&mut *tx).await?;
    let [(locator, instance)] = live.as_slice() else {
        return Ok(if live.is_empty() {
            Adoption::Settled
        } else {
            Adoption::Unadopted
        });
    };
    let Some((_, owner)) = locator.rsplit_once(':').filter(|_| instance == local) else {
        return Ok(Adoption::Unadopted);
    };
    let SpawnNonceMarker::Known(nonce) = observe_spawn_nonce_marker(owner) else {
        return Ok(Adoption::Unadopted);
    };
    let binding = serde_json::json!({"host":"tmux","endpoint":local,"owner":owner,
        "root":session_host::current_tmux_owner_marker(),"execution_nonce":nonce});
    match adoption::adopt_on_tx(&mut tx, id, local, locator, &binding).await {
        Ok(true) => {
            tx.commit().await?;
            Ok(Adoption::Settled)
        }
        Ok(false) | Err(adoption::Error::Native(_)) => Ok(Adoption::Unadopted),
        Err(adoption::Error::Storage(error)) => Err(error),
    }
}

async fn switch(
    pool: &PgPool,
    ctx: &IntakeRouterContext<'_>,
    id: &OwnerIdentity,
    policy: &str,
    pair: [String; 2],
    fixed: bool,
) -> Result<Option<IntakeRouterDecision>, sqlx::Error> {
    if let Adoption::Unadopted = adopt_local(pool, id, ctx.leader_instance_id).await? {
        return Ok(fixed.then(|| required_block("O home session binding is unverified".into())));
    }
    let (agent, labels) = agent_id_and_preferred_labels(pool, policy)
        .await?
        .map(|(agent, _, labels)| (agent, labels))
        .unwrap_or_default();
    let context = snapshot::Context {
        policy_channel: policy.into(),
        pair,
        fixed,
        gateway: Some(ctx.leader_instance_id.into()),
        auth_profile: crate::services::cluster::readiness::expected_auth_profile(
            ctx.provider,
            ctx.channel_id,
            &agent,
        ),
        lease_seconds: i64::try_from(worker_heartbeat_lease_secs()).unwrap_or(i64::MAX),
    };
    let mut tx = pool.begin().await?;
    let shared = snapshot::read_on_tx(&mut tx, id, &context).await?;
    tx.commit().await?;
    let target = match shared.target() {
        Target::Selected(target) => target.to_owned(),
        Target::Held(reason) => {
            return Ok(Some(required_block(format!(
                "input fallback held: {reason:?}"
            ))));
        }
    };
    // A managed channel keeps its PG owner even for the same target; placement never re-picks it.
    // A local file on its own owner (or unowned home) runs here as before, after earlier input.
    if ctx.has_nonportable_uploads
        && target == ctx.leader_instance_id
        && shared
            .owner
            .as_ref()
            .map_or(shared.home.as_deref() == Some(target.as_str()), |o| {
                o.status == "active" && o.owner_instance_id == target
            })
    {
        return local_after_earlier_input(pool, ctx, id, target)
            .await
            .map(Some);
    }
    // A local path cannot cross Macs; the queue's explicit rejection notice applies instead.
    let local_upload = ctx.has_nonportable_uploads;
    if local_upload {
        return Ok(Some(IntakeRouterDecision::Blocked {
            reason: IntakeBlockedReason::NonPortableAttachmentRoutedTarget {
                target_instance_id: target,
            },
        }));
    }
    let mut payload = build_payload_for_insert(ctx, &target, &labels, &agent);
    if let Some(agent) = shared.proof["agents"]
        .as_array()
        .and_then(|agents| agents.iter().find(|a| a["id"] == payload.agent_id))
    {
        payload.execution_requirements = agent["requirements"].clone();
    }
    let pending = custody::stage(
        pool,
        custody::StageRequest {
            payload: &payload,
            home_revision: shared.raw_revision,
            wait_generation: shared.owner.as_ref().map(|o| o.generation),
            grace_seconds: 0,
        },
    )
    .await?;
    // Every held row gets a plan; only the head may move, otherwise it waits for advance_pending.
    let Some((head, planned)) = plan::replan_held(pool, id, &context).await? else {
        return Ok(Some(forwarded(target, pending)));
    };
    cleanup::resume_head(pool, id, head, &planned, super::super::switch_timeout()).await?;
    let target = if head == pending {
        planned.target
    } else {
        target
    };
    Ok(Some(forwarded(target, pending)))
}

/// Earlier open or held input runs first; the queued item is restored, never consumed, meanwhile.
async fn local_after_earlier_input(
    pool: &PgPool,
    ctx: &IntakeRouterContext<'_>,
    id: &OwnerIdentity,
    target: String,
) -> Result<IntakeRouterDecision, sqlx::Error> {
    // NoOwner keeps the stale-pending local exception from running past the earlier input.
    let resolved_owner = ResolvedSessionOwner::NoOwner;
    if let Some(route) = existing_open_route(pool, ctx.channel_id).await? {
        let decision = model::open_route_decision(route, ctx.user_msg_id, resolved_owner);
        return Ok(decision);
    }
    if held_any(pool, id).await? {
        return Ok(IntakeRouterDecision::DeferredOpenRoute {
            target_instance_id: target,
            open_route_status: None,
            open_route_id: None,
            open_route_age_secs: None,
            resolved_owner,
        });
    }
    Ok(IntakeRouterDecision::RanLocal {
        reason: RanLocalReason::NodeOverrideIsLeader,
    })
}

async fn held_any(pool: &PgPool, id: &OwnerIdentity) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intake_outbox WHERE provider=$1 AND channel_id=$2 AND routing_state='held')")
        .bind(id.provider()).bind(id.raw_channel_id()).fetch_one(pool).await
}

fn forwarded(target: String, pending: i64) -> IntakeRouterDecision {
    IntakeRouterDecision::Forwarded {
        target_instance_id: target,
        outbox_id: pending,
        basis: IntakeRoutingBasis::NodeOverride,
    }
}
