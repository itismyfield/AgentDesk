use crate::db::channel_custody_lock;
use crate::db::dispatched_sessions::hosted_execution::external;
use crate::services::cluster::intake_router_hook::owner_record::{
    OwnerIdentity, adoption, cleanup, custody, fallback::Target, plan, snapshot,
};
use crate::services::{cluster::intake_router_hook::*, session_host};
use sqlx::{Postgres, Transaction};

pub struct Prepared {
    shared: snapshot::Shared,
    agent: String,
    labels: Vec<String>,
}

impl Prepared {
    pub fn remote(&self, local: &str) -> bool {
        self.shared.context.fixed && self.shared.context.pair[0] != local
    }
}

enum Placement {
    Ordinary,
    Blocked(IntakeBlockedReason),
    Planned(Box<Prepared>),
}

pub async fn check_attached(pool: &PgPool, channel: &str) -> Result<(), IntakeBlockedReason> {
    if external::detached(pool, channel).await.map_err(
        |error| match IntakeBlockedReason::postgres("external adoption", error) {
            IntakeBlockedReason::RoutingDependencyFailed { detail } => {
                IntakeBlockedReason::OwnerLookupFailed { detail }
            }
            retried => retried,
        },
    )? {
        return Err(IntakeBlockedReason::ExternalSessionUnbound);
    }
    Ok(())
}

pub async fn prepare_input(
    pool: &PgPool,
    id: &OwnerIdentity,
    policy: &str,
    gateway: &str,
    mode: IntakeRoutingMode,
) -> Result<Option<Box<Prepared>>, IntakeBlockedReason> {
    intake_route::resolve_input_channel(id.provider(), id.raw_channel_id().parse().ok())
        .await
        .map_err(|detail| IntakeBlockedReason::RoutingDependencyFailed { detail })?;
    match prepare(pool, id, policy, gateway, mode, None)
        .await
        .map_err(|e| IntakeBlockedReason::postgres("input fallback", e))?
    {
        Placement::Ordinary => Ok(None),
        Placement::Blocked(reason) => Err(reason),
        Placement::Planned(prepared) => Ok(Some(prepared)),
    }
}

async fn prepare(
    pool: &PgPool,
    id: &OwnerIdentity,
    policy: &str,
    gateway: &str,
    mode: IntakeRoutingMode,
    routine: Option<bool>,
) -> Result<Placement, sqlx::Error> {
    use session_host::thread_host::Mode;
    let provider = id.provider();
    let channel = id.raw_channel_id();
    let site = channel.parse().ok().and_then(|raw| {
        intake_route::site_home(provider, raw)
            .map(|(parent, home, routed)| (raw, parent.to_string(), home, routed))
    });
    let configured = crate::services::cluster::input_fallback_config::current().0;
    let fallback = configured.pair_for(channel, policy).cloned();
    if site.is_none() && fallback.is_none() {
        return Ok(Placement::Ordinary);
    }
    let inherits = site
        .as_ref()
        .is_some_and(|(_, parent, _, _)| parent == policy);
    let policy = site
        .as_ref()
        .map_or(policy, |(_, parent, _, _)| parent.as_str());
    let (agent, labels) = agent_id_and_preferred_labels(pool, policy)
        .await?
        .map(|(agent, _, labels)| (agent, labels))
        .unwrap_or_default();
    let mut tx = pool.begin().await?;
    channel_custody_lock::lock(&mut tx, id).await?;
    let mut owner = owner_record::read_latest_owner_in_tx(&mut tx, id).await?;
    let proof = snapshot::home_rows(&mut tx, id, policy).await?;
    let new_thread = routine == Some(true);
    let live: Vec<(String, String)> = if !new_thread
        && owner.as_ref().is_none_or(|o| o.status != "active")
    {
        sqlx::query_as("SELECT COALESCE(session_key,''),COALESCE(instance_id,'') FROM sessions WHERE LOWER(BTRIM(provider))=$1 AND channel_id=$2 AND COALESCE(LOWER(BTRIM(status)),'') NOT IN ('disconnected','aborted') LIMIT 2")
            .bind(provider).bind(channel).fetch_all(&mut *tx).await?
    } else {
        Vec::new()
    };
    let mut default_fallback = None;
    let mut fixed = None;
    if let Some((raw, _, home, routed)) = &site {
        let previous: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT routing_plan->'home_proof' FROM intake_outbox WHERE provider=$1 AND channel_id=$2
                AND routing_receipt_id IS NOT NULL AND routing_plan IS NOT NULL ORDER BY id DESC LIMIT 1")
            .bind(provider).bind(channel).fetch_optional(&mut *tx).await?;
        let previous = previous.unwrap_or_default();
        let managed = !new_thread && previous["o_home"].is_string();
        let (selected, default, conflict) = snapshot::home_choices(&proof);
        let active = owner
            .as_ref()
            .filter(|o| !new_thread && o.status == "active");
        let kind = crate::domain::provider::ProviderKind::from_str_or_unsupported(provider);
        let surface = session_host::surface_policy::mode(&kind, *raw);
        let previous_site = previous["site_home"]
            .as_str()
            .or_else(|| previous["default_fallback"].as_str());
        let site_change =
            managed && selected.is_none() && previous_site.is_some_and(|previous| previous != home);
        if let Some(owner) = active.filter(|owner| {
            let remote_thread = channel != policy && owner.owner_instance_id != gateway;
            !site_change
                && (managed || *routed || selected.is_some() || remote_thread)
                && surface.is_ok()
        }) {
            fixed = Some(owner.owner_instance_id.clone());
        } else if let Some(node) = selected {
            fixed = Some(node.to_owned());
            if !routed
                && inherits
                && mode == IntakeRoutingMode::Enforce
                && surface == Ok(Mode::Stream)
            {
                default_fallback = Some(home.clone());
            }
        } else if *routed || site_change {
            fixed = Some(home.clone());
        } else if mode == IntakeRoutingMode::Enforce
            && active.is_none()
            && live.is_empty()
            && inherits
        {
            if conflict {
                return Ok(Placement::Blocked(
                    IntakeBlockedReason::RoutingDependencyFailed {
                        detail: "input fallback held: HomeConflict".into(),
                    },
                ));
            }
            if let (Ok(mode), Some(node)) = (surface, default) {
                if mode == Mode::Tui {
                    let worker: Option<serde_json::Value> = sqlx::query_scalar(
                        "SELECT jsonb_build_object('capabilities',capabilities) FROM worker_nodes WHERE instance_id=$1")
                        .bind(node).fetch_optional(&mut *tx).await?;
                    if worker.is_some_and(|w| {
                        crate::services::cluster::intake_worker_capabilities::direct_relay(&w)
                            || w["capabilities"]["execution_readiness"]["os"] == "windows"
                    }) {
                        return Ok(Placement::Blocked(IntakeBlockedReason::StreamRequired));
                    }
                }
                fixed = Some(node.to_owned());
                default_fallback = Some(home.clone());
            }
        }
        if managed && fixed.is_none() {
            fixed = Some(home.clone());
        }
    }
    let Some(pair) = fixed
        .as_ref()
        .map(|node| [node.clone(), gateway.into()])
        .or(fallback)
    else {
        return Ok(Placement::Ordinary);
    };
    if !live.is_empty() && owner.is_none() {
        if routine.is_some() || !adopt_local(&mut tx, id, gateway, &live).await? {
            return Ok(if fixed.is_some() {
                Placement::Blocked(IntakeBlockedReason::RoutingDependencyFailed {
                    detail: "O home session binding is unverified".into(),
                })
            } else {
                Placement::Ordinary
            });
        }
        owner = owner_record::read_latest_owner_in_tx(&mut tx, id).await?;
    }
    let context = snapshot::Context {
        policy_channel: policy.into(),
        pair,
        fixed: fixed.is_some(),
        site_home: site
            .as_ref()
            .filter(|_| fixed.is_some())
            .map(|s| s.2.clone()),
        default_fallback,
        gateway: Some(gateway.into()),
        auth_profile: Some(crate::services::cluster::readiness::expected_auth_profile(
            provider, channel, &agent,
        )),
        lease_seconds: i64::try_from(worker_heartbeat_lease_secs()).unwrap_or(i64::MAX),
    };
    let shared = snapshot::read_observed(&mut tx, id, &context, proof, owner).await?;
    tx.commit().await?;
    Ok(Placement::Planned(Box::new(Prepared {
        shared,
        agent,
        labels,
    })))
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
    let prepared = match prepare(pool, &id, channel, gateway, mode, Some(new_thread)).await? {
        Placement::Ordinary => return Ok(None),
        Placement::Blocked(_) => return Ok(Some(None)),
        Placement::Planned(prepared) => prepared,
    };
    let shared = prepared.shared;
    if shared.context.fixed
        && shared.availability[0] != owner_record::fallback::Availability::Available
    {
        return Ok(Some(None));
    }
    Ok(Some(match shared.target() {
        Target::Selected(node) => Some(node.to_owned()),
        Target::Held(_) => None,
    }))
}

async fn adopt_local(
    tx: &mut Transaction<'_, Postgres>,
    id: &OwnerIdentity,
    local: &str,
    live: &[(String, String)],
) -> Result<bool, sqlx::Error> {
    use crate::services::tui_prompt_dedupe::binding_context::{
        SpawnNonceMarker, observe_spawn_nonce_marker,
    };
    let [(locator, instance)] = live else {
        return Ok(false);
    };
    let Some((_, owner)) = locator.rsplit_once(':').filter(|_| instance == local) else {
        return Ok(false);
    };
    let SpawnNonceMarker::Known(nonce) = observe_spawn_nonce_marker(owner) else {
        return Ok(false);
    };
    let session_host::HostKindMarker::Known(host) = session_host::read_host_kind_marker(owner)
    else {
        return Ok(false);
    };
    let binding = serde_json::json!({"host":host.as_str(),"endpoint":local,"owner":owner,
        "root":session_host::current_tmux_owner_marker(),"execution_nonce":nonce});
    match adoption::adopt_on_tx(tx, id, local, locator, &binding).await {
        Ok(adopted) => Ok(adopted),
        Err(adoption::Error::Native(_)) => Ok(false),
        Err(adoption::Error::Storage(error)) => Err(error),
    }
}

pub(super) async fn switch(
    pool: &PgPool,
    ctx: &IntakeRouterContext<'_>,
    prepared: Prepared,
) -> Result<IntakeRouterDecision, sqlx::Error> {
    let id = &OwnerIdentity::new(ctx.provider, ctx.channel_id);
    let Prepared {
        shared,
        agent,
        labels,
    } = prepared;
    let target = match shared.target() {
        Target::Selected(target) => target.to_owned(),
        Target::Held(reason) => {
            return Ok(required_block(format!("input fallback held: {reason:?}")));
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
        return local_after_earlier_input(pool, ctx, id, target).await;
    }
    if ctx.has_nonportable_uploads {
        return Ok(IntakeRouterDecision::Blocked {
            reason: IntakeBlockedReason::NonPortableAttachmentRoutedTarget {
                target_instance_id: target,
            },
        });
    }
    let payload = build_payload_for_insert(ctx, &target, &labels, &agent);
    let (pending, first_plan) = custody::stage_with_plan(pool, &payload, &shared).await?;
    let (head, planned) = match first_plan {
        Some(plan) => (pending, plan),
        None => match plan::replan_held(pool, id, &shared.context).await? {
            Some(head) => head,
            None => return Ok(forwarded(target, pending)),
        },
    };
    cleanup::resume_head(pool, id, head, &planned, super::super::switch_timeout()).await?;
    let target = if head == pending {
        planned.target
    } else {
        target
    };
    Ok(forwarded(target, pending))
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
