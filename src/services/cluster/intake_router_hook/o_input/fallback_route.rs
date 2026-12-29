use crate::db::channel_custody_lock;
use crate::db::dispatched_sessions::hosted_execution::external;
use crate::services::cluster::intake_router_hook::owner_record::{
    OwnerIdentity, adoption, cleanup, custody, fallback::Target, plan, snapshot,
};
use crate::services::{cluster::intake_router_hook::*, session_host};

pub(super) async fn route(
    pool: &PgPool,
    ctx: &IntakeRouterContext<'_>,
) -> Option<IntakeRouterDecision> {
    let id = OwnerIdentity::new(ctx.provider, ctx.channel_id);
    match external::detached(pool, id.raw_channel_id()).await {
        Ok(true) => {
            return Some(IntakeRouterDecision::Blocked {
                reason: IntakeBlockedReason::ExternalSessionUnbound,
            });
        }
        Ok(false) => {}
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
    let fixed = match fixed_home(pool, &id, ctx.policy_channel_id, ctx.mode, false).await {
        Ok(home) => home,
        Err(reason) => return Some(IntakeRouterDecision::Blocked { reason }),
    };
    let (policy, pair, fixed) = placements(
        ctx.channel_id,
        ctx.policy_channel_id,
        ctx.leader_instance_id,
        fixed,
    )?;
    match switch(pool, ctx, &id, &policy, pair, fixed).await {
        Ok(decision) => decision,
        Err(error) => Some(IntakeRouterDecision::Blocked {
            reason: IntakeBlockedReason::postgres("input fallback", error),
        }),
    }
}

pub async fn fixed_home(
    pool: &PgPool,
    id: &OwnerIdentity,
    policy: &str,
    mode: IntakeRoutingMode,
    new_thread: bool,
) -> Result<Option<(u64, String)>, IntakeBlockedReason> {
    use session_host::thread_host::Mode;
    let provider = id.provider();
    let Ok(channel) = id.raw_channel_id().parse() else {
        return Ok(None);
    };
    let Some((parent, home, routed)) = intake_route::configured_home(provider, channel) else {
        return Ok(None);
    };
    type Home = (
        bool,
        Option<String>,
        bool,
        Option<String>,
        Option<String>,
        Option<serde_json::Value>,
    );
    let (managed, owner, live, selected, default, node): Home = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "WITH agent AS (SELECT default_execution_node_id AS target FROM {} LIMIT 1)
         SELECT COALESCE((SELECT routing_plan #>> '{{home_proof,o_home}}' IS NOT NULL FROM intake_outbox
           WHERE provider=$2 AND channel_id=$3 AND routing_receipt_id IS NOT NULL AND routing_plan IS NOT NULL ORDER BY id DESC LIMIT 1),false),
           (SELECT owner_instance_id FROM intake_session_owners WHERE provider=$2 AND raw_channel_id=$3 AND status='active'),
           EXISTS(SELECT 1 FROM sessions WHERE LOWER(BTRIM(provider))=$2 AND channel_id=$3 AND COALESCE(LOWER(BTRIM(status)),'') NOT IN ('disconnected','aborted')),
           (SELECT home_instance_id FROM channel_home_preferences WHERE provider=$2 AND raw_channel_id=$4),
           (SELECT target FROM agent), (SELECT jsonb_build_object('capabilities',capabilities) FROM worker_nodes WHERE instance_id=(SELECT target FROM agent))",
        crate::db::agents::CHANNEL_AGENTS_SQL)))
        .bind(policy).bind(provider).bind(id.raw_channel_id()).bind(parent.to_string())
        .fetch_one(pool).await.map_err(|e| IntakeBlockedReason::postgres("O home history", e))?;
    let kind = crate::domain::provider::ProviderKind::from_str_or_unsupported(provider);
    let surface = session_host::surface_policy::mode(&kind, channel);
    let fresh = new_thread || owner.is_none() && !live;
    let pinned = owner.filter(|_| managed && !new_thread && surface == Ok(Mode::Stream));
    let direct = || {
        node.is_some_and(|n| {
            crate::services::cluster::intake_worker_capabilities::direct_relay(&n)
                || n["capabilities"]["execution_readiness"]["os"] == "windows"
        })
    };
    let default = default.filter(|_| fresh && mode == IntakeRoutingMode::Enforce);
    let target = match (pinned.or(selected), default, surface) {
        (Some(target), _, _) | (_, Some(target), Ok(Mode::Stream)) => target,
        (_, Some(_), Ok(Mode::Tui)) if direct() => return Err(IntakeBlockedReason::StreamRequired),
        _ if routed || managed => home,
        _ => return Ok(None),
    };
    Ok(Some((parent, target)))
}

fn placements(
    channel: &str,
    policy: &str,
    gateway: &str,
    fixed: Option<(u64, String)>,
) -> Option<(String, [String; 2], bool)> {
    let parent = fixed.as_ref().map(|(parent, _)| parent.to_string());
    let policy = parent.as_deref().unwrap_or(policy);
    let configured = crate::services::cluster::input_fallback_config::current().0;
    fixed
        .as_ref()
        .map(|(_, home)| [home.clone(), gateway.into()])
        .or_else(|| configured.pair_for(channel, policy).cloned())
        .map(|pair| (policy.to_owned(), pair, fixed.is_some()))
}

pub(crate) async fn routine_target(
    pool: &PgPool,
    provider: &str,
    channel: &str,
    gateway: &str,
    new_thread: bool,
) -> Result<Option<Option<String>>, sqlx::Error> {
    let id = OwnerIdentity::new(provider, channel);
    if external::detached(pool, id.raw_channel_id()).await? {
        return Ok(Some(None));
    }
    let mode = effective_intake_routing_config().mode;
    let Ok(home) = fixed_home(pool, &id, channel, mode, new_thread).await else {
        return Ok(Some(None));
    };
    let Some((policy, pair, fixed)) = placements(channel, channel, gateway, home) else {
        return Ok(None);
    };
    let (ctx, _) = policy_context(pool, provider, channel, &policy, gateway, pair, fixed).await?;
    let mut tx = pool.begin().await?;
    let shared = snapshot::read_without_custody(&mut tx, &id, &ctx).await?;
    if fixed && shared.availability[0] != owner_record::fallback::Availability::Available {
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
    let session_host::HostKindMarker::Known(host) = session_host::read_host_kind_marker(owner)
    else {
        return Ok(Adoption::Unadopted);
    };
    let binding = serde_json::json!({"host":host.as_str(),"endpoint":local,"owner":owner,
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

async fn policy_context(
    pool: &PgPool,
    provider: &str,
    channel: &str,
    policy: &str,
    gateway: &str,
    pair: [String; 2],
    fixed: bool,
) -> Result<(snapshot::Context, (String, Vec<String>)), sqlx::Error> {
    let (agent, labels) = agent_id_and_preferred_labels(pool, policy)
        .await?
        .map(|(agent, _, labels)| (agent, labels))
        .unwrap_or_default();
    let context = snapshot::Context {
        policy_channel: policy.into(),
        pair,
        fixed,
        gateway: Some(gateway.into()),
        auth_profile: Some(crate::services::cluster::readiness::expected_auth_profile(
            provider, channel, &agent,
        )),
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
    fixed: bool,
) -> Result<Option<IntakeRouterDecision>, sqlx::Error> {
    if let Adoption::Unadopted = adopt_local(pool, id, ctx.leader_instance_id).await? {
        return Ok(fixed.then(|| required_block("O home session binding is unverified".into())));
    }
    let (context, (agent, labels)) = policy_context(
        pool,
        ctx.provider,
        ctx.channel_id,
        policy,
        ctx.leader_instance_id,
        pair,
        fixed,
    )
    .await?;
    let mut tx = pool.begin().await?;
    let shared = snapshot::read_on_tx(&mut tx, id, &context).await?;
    tx.commit().await?;
    if fixed
        && ctx.mode == IntakeRoutingMode::Enforce
        && shared.owner.as_ref().is_some_and(|owner| {
            owner.status == "active" && owner.owner_instance_id != context.pair[0]
        })
        && ctx
            .channel_id
            .parse()
            .is_ok_and(session_host::surface_policy::relayed)
    {
        return Ok(Some(IntakeRouterDecision::Blocked {
            reason: IntakeBlockedReason::Transient(TransientIntake::ExecutionRead),
        }));
    }
    let target = match shared.target() {
        Target::Selected(target) => target.to_owned(),
        Target::Held(reason) => {
            return Ok(Some(required_block(format!(
                "input fallback held: {reason:?}"
            ))));
        }
    };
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
    let (pending, first_plan) = custody::stage_with_plan(pool, &payload, &shared).await?;
    let (head, planned) = match first_plan {
        Some(plan) => (pending, plan),
        None => match plan::replan_held(pool, id, &context).await? {
            Some(head) => head,
            None => return Ok(Some(forwarded(target, pending))),
        },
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
