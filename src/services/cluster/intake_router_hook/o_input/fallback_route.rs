use crate::db::channel_custody_lock;
use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState, external};
use crate::services::cluster::intake_router_hook::owner_record::{
    OwnerIdentity, adoption, cleanup, custody, fallback::Target, plan, snapshot,
};
use crate::services::{cluster::intake_router_hook::*, session_host};

pub(super) async fn route(
    pool: &PgPool,
    ctx: &IntakeRouterContext<'_>,
    local_quiet: bool,
) -> Option<IntakeRouterDecision> {
    let id = OwnerIdentity::new(ctx.provider, ctx.channel_id);
    let external = match external_home(pool, &id).await {
        Ok(Some(None)) => {
            return Some(IntakeRouterDecision::Blocked {
                reason: IntakeBlockedReason::ExternalSessionUnbound,
            });
        }
        Ok(external) => external.flatten(),
        Err(error) => {
            let reason = match IntakeBlockedReason::postgres("external adoption", error) {
                IntakeBlockedReason::RoutingDependencyFailed { detail } => {
                    IntakeBlockedReason::OwnerLookupFailed { detail }
                }
                retried => retried,
            };
            return Some(IntakeRouterDecision::Blocked { reason });
        }
    };
    let adopted = external.is_some();
    let (policy, pair, fixed, selected) = match placements(
        pool,
        &id,
        ctx.provider,
        ctx.channel_id,
        ctx.policy_channel_id,
        ctx.leader_instance_id,
        external,
    )
    .await
    {
        Ok(value) => value?,
        Err(error) => {
            return Some(IntakeRouterDecision::Blocked {
                reason: IntakeBlockedReason::postgres("O home history", error),
            });
        }
    };
    match switch(
        pool,
        ctx,
        &id,
        &policy,
        pair,
        (fixed, adopted, selected, local_quiet),
    )
    .await
    {
        Ok(decision) => decision,
        Err(error) => Some(IntakeRouterDecision::Blocked {
            reason: IntakeBlockedReason::postgres("input fallback", error),
        }),
    }
}

async fn external_home(
    pool: &PgPool,
    id: &OwnerIdentity,
) -> Result<Option<Option<(String, String)>>, sqlx::Error> {
    let row = external::load_external_by_thread_pg(pool, id.raw_channel_id()).await?;
    Ok(row.map(|row| match row.record {
        HostedRecord::Known(record) if record.state == HostedState::Bound => {
            let parent = record.external()?.parent_channel_id.clone();
            (record.owner.provider == id.provider()).then_some((parent, record.owner.owner_node))
        }
        _ => None,
    }))
}

async fn placements(
    pool: &PgPool,
    id: &OwnerIdentity,
    provider: &str,
    channel: &str,
    policy: &str,
    gateway: &str,
    external: Option<(String, String)>,
) -> Result<Option<(String, [String; 2], bool, bool)>, sqlx::Error> {
    if let Some((parent, node)) = external {
        return Ok(Some((parent, [node.clone(), node], true, false)));
    }
    let mut fixed = None;
    if let Ok(channel) = channel.parse::<u64>()
        && let Some((policy, home, routed)) = intake_route::configured_home(provider, channel)
    {
        if intake_route::opted_home(Some(pool), provider, channel).await? {
            return Ok(Some((
                policy.to_string(),
                [home, gateway.into()],
                true,
                true,
            )));
        }
        if routed
            || plan::channel_proof(pool, id)
                .await?
                .is_some_and(|proof| proof["o_home"].is_string())
        {
            fixed = Some((policy.to_string(), home));
        }
    }
    let policy = fixed.as_ref().map_or(policy, |(parent, _)| parent.as_str());
    let configured = crate::services::cluster::input_fallback_config::current().0;
    Ok(fixed
        .as_ref()
        .map(|(_, home)| [home.clone(), gateway.into()])
        .or_else(|| configured.pair_for(channel, policy).cloned())
        .map(|pair| (policy.to_owned(), pair, fixed.is_some(), false)))
}

pub(crate) async fn routine_target(
    pool: &PgPool,
    provider: &str,
    channel: &str,
    gateway: &str,
    new_thread: bool,
) -> Result<Option<Option<String>>, sqlx::Error> {
    let id = OwnerIdentity::new(provider, channel);
    let external = match external_home(pool, &id).await? {
        Some(None) => return Ok(Some(None)),
        external => external.flatten(),
    };
    let adopted = external.is_some();
    let Some((policy, pair, fixed, selected)) =
        placements(pool, &id, provider, channel, channel, gateway, external).await?
    else {
        return Ok(None);
    };
    let (ctx, _) = policy_context(
        pool,
        provider,
        channel,
        &policy,
        gateway,
        pair,
        (fixed, adopted, selected),
    )
    .await?;
    let mut tx = pool.begin().await?;
    let shared = snapshot::read_without_custody(&mut tx, &id, &ctx).await?;
    if fixed
        && !selected
        && shared.availability[0] != owner_record::fallback::Availability::Available
    {
        return Ok(Some(None));
    }
    if !new_thread && shared.owner.is_none() && sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM sessions WHERE LOWER(BTRIM(provider))=$1 AND channel_id=$2
         AND COALESCE(LOWER(BTRIM(status)),'') NOT IN ('disconnected','aborted'))",
    ).bind(provider).bind(channel).fetch_one(&mut *tx).await? {
        return Ok(fixed.then_some(None));
    }
    Ok(Some(match shared.target() {
        Target::Selected(node) => Some(node.to_owned()),
        Target::Held(_) => None,
    }))
}

enum Adoption {
    Settled,
    Unadopted,
}

async fn adopt_local(
    pool: &PgPool,
    id: &OwnerIdentity,
    local: &str,
    selected: bool,
    local_quiet: bool,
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
    let live: Vec<(String, String, bool)> = sqlx::query_as("SELECT session_key,instance_id,status IN ('idle','disconnected') AND active_dispatch_id IS NULL FROM sessions WHERE LOWER(BTRIM(provider))=$1 AND channel_id=$2 AND (COALESCE(LOWER(BTRIM(status)),'') NOT IN ('disconnected','aborted') OR ($3 AND hosted_execution IS NOT NULL)) FOR UPDATE")
        .bind(id.provider()).bind(id.raw_channel_id()).bind(selected).fetch_all(&mut *tx).await?;
    let [(locator, instance, settled)] = live.as_slice() else {
        return Ok(if live.is_empty() {
            Adoption::Settled
        } else {
            Adoption::Unadopted
        });
    };
    if selected && (!settled || !local_quiet) {
        return Ok(Adoption::Unadopted);
    }
    let Some((_, owner)) = locator.rsplit_once(':').filter(|_| instance == local) else {
        return Ok(Adoption::Unadopted);
    };
    let SpawnNonceMarker::Known(nonce) = observe_spawn_nonce_marker(owner) else {
        return Ok(Adoption::Unadopted);
    };
    let session_host::HostKindMarker::Known(host) = session_host::read_host_kind_marker(owner)
    else {
        return Ok(Adoption::Unadopted);
    };
    let binding = serde_json::json!({"host":host.as_str(),"endpoint":local,"owner":owner,
        "root":session_host::current_tmux_owner_marker(),"execution_nonce":nonce});
    match adoption::adopt_on_tx(&mut tx, id, local, locator, &binding, selected).await {
        Ok(true) => {
            tx.commit().await?;
            Ok(Adoption::Settled)
        }
        Ok(false) | Err(adoption::Error::Native(_)) => Ok(Adoption::Unadopted),
        Err(adoption::Error::Storage(error)) => Err(error),
    }
}

async fn policy_context(
    pool: &PgPool,
    provider: &str,
    channel: &str,
    policy: &str,
    gateway: &str,
    pair: [String; 2],
    (fixed, adopted, selected): (bool, bool, bool),
) -> Result<(snapshot::Context, (String, Vec<String>)), sqlx::Error> {
    let (agent, labels) = agent_id_and_preferred_labels(pool, policy)
        .await?
        .map(|(agent, _, labels)| (agent, labels))
        .unwrap_or_default();
    let context = snapshot::Context {
        policy_channel: policy.into(),
        pair,
        fixed,
        selected,
        gateway: Some(gateway.into()),
        auth_profile: (!adopted).then(|| {
            crate::services::cluster::readiness::expected_auth_profile(provider, channel, &agent)
        }),
        lease_seconds: i64::try_from(worker_heartbeat_lease_secs()).unwrap_or(i64::MAX),
    };
    Ok((context, (agent, labels)))
}

async fn switch(
    pool: &PgPool,
    ctx: &IntakeRouterContext<'_>,
    id: &OwnerIdentity,
    policy: &str,
    pair: [String; 2],
    (fixed, adopted, selected, local_quiet): (bool, bool, bool, bool),
) -> Result<Option<IntakeRouterDecision>, sqlx::Error> {
    if let Adoption::Unadopted =
        adopt_local(pool, id, ctx.leader_instance_id, selected, local_quiet).await?
    {
        return Ok(if selected {
            Some(IntakeRouterDecision::Blocked {
                reason: IntakeBlockedReason::Transient(TransientIntake::ExecutionRead),
            })
        } else {
            fixed.then(|| required_block("O home session binding is unverified".into()))
        });
    }
    let (context, (agent, labels)) = policy_context(
        pool,
        ctx.provider,
        ctx.channel_id,
        policy,
        ctx.leader_instance_id,
        pair,
        (fixed, adopted, selected),
    )
    .await?;
    let mut tx = pool.begin().await?;
    let shared = snapshot::read_on_tx(&mut tx, id, &context).await?;
    tx.commit().await?;
    let target = match shared.target() {
        Target::Selected(target) => target.to_owned(),
        Target::Held(owner_record::fallback::Held::OwnershipPending) => {
            return Ok(Some(IntakeRouterDecision::Blocked {
                reason: IntakeBlockedReason::Transient(TransientIntake::ExecutionRead),
            }));
        }
        Target::Held(reason) => {
            return Ok(Some(required_block(format!(
                "input fallback held: {reason:?}"
            ))));
        }
    };
    if (adopted || ctx.has_nonportable_uploads)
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
    if adopted {
        let Some(plan) = plan::build(&shared)? else {
            return Ok(Some(required_block("adopted session has no route".into())));
        };
        let outcome = custody::forward_adopted(pool, &payload, &plan).await?;
        return Ok(Some(adopted_decision(target, outcome)));
    }
    let pending = custody::stage_selected(
        pool,
        custody::StageRequest {
            payload: &payload,
            home_revision: shared.raw_revision,
            wait_generation: shared.owner.as_ref().map(|o| o.generation),
            grace_seconds: 0,
        },
        selected,
    )
    .await?;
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

async fn local_after_earlier_input(
    pool: &PgPool,
    ctx: &IntakeRouterContext<'_>,
    id: &OwnerIdentity,
    target: String,
) -> Result<IntakeRouterDecision, sqlx::Error> {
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

fn adopted_decision(
    target: String,
    outcome: owner_record::AdmissionOutcome,
) -> IntakeRouterDecision {
    use owner_record::AdmissionOutcome::*;
    let resolved_owner = ResolvedSessionOwner::LiveForeign;
    match outcome {
        Inserted { outbox_id } => forwarded(target, outbox_id),
        IdempotentHit { .. } | SkippedDuplicate { .. } => {
            IntakeRouterDecision::SkippedDuplicate { resolved_owner }
        }
        DeferredOpenRoute {
            existing_outbox_id,
            existing_target_instance_id,
        } => IntakeRouterDecision::DeferredOpenRoute {
            target_instance_id: existing_target_instance_id,
            open_route_status: None,
            open_route_id: Some(existing_outbox_id),
            open_route_age_secs: None,
            resolved_owner,
        },
    }
}
