use super::{OwnerIdentity, OwnerRecordSnapshot, fallback};
use crate::db::channel_custody_lock;
use crate::services::cluster::{execution_requirements::ExecutionRequirements, readiness};
use fallback::{Availability, Held, Target};
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};

#[derive(Clone)]
pub struct Context {
    pub policy_channel: String,
    pub(crate) fixed: bool,
    pub(crate) default_fallback: Option<String>,
    pub(crate) site_home: Option<String>,
    pub pair: [String; 2],
    pub gateway: Option<String>,
    pub auth_profile: Option<String>,
    pub lease_seconds: i64,
}

pub struct Shared {
    pub context: Context,
    pub home: Option<String>,
    pub conflict: bool,
    pub proof: Value,
    pub availability: [Availability; 2],
    pub owner: Option<OwnerRecordSnapshot>,
    pub raw_revision: i64,
}

impl Shared {
    #[cfg(any(test, feature = "test-support"))]
    pub fn target_for_test(&self) -> Target<'_> {
        self.target()
    }

    pub(crate) fn target(&self) -> Target<'_> {
        if self.context.gateway.is_none() {
            return Target::Held(Held::NoGateway);
        }
        if self.context.fixed && (self.context.default_fallback.is_none() || !self.conflict) {
            return Target::Selected(&self.context.pair[0]);
        }
        fallback::choose_target(
            self.home.as_deref(),
            self.conflict,
            &self.context.pair,
            self.availability,
        )
    }
}

pub(crate) fn home_choices(proof: &Value) -> (Option<&str>, Option<&str>, bool) {
    let selected = [&proof["raw"], &proof["parent"]]
        .into_iter()
        .find(|row| row["mode"] == "override")
        .and_then(|row| row["home_instance_id"].as_str());
    let mut defaults = proof["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| a["home"].as_str());
    let first = defaults.next().flatten();
    let conflict = selected.is_none() && defaults.any(|node| node != first);
    (selected, first.filter(|_| !conflict), conflict)
}

pub(crate) async fn home_rows(
    tx: &mut Transaction<'_, Postgres>,
    id: &OwnerIdentity,
    policy_channel: &str,
) -> Result<Value, sqlx::Error> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT jsonb_build_object(
         'raw',(SELECT to_jsonb(h)-'updated_at' FROM channel_home_preferences h WHERE provider=$3 AND raw_channel_id=$2),
         'parent',(SELECT to_jsonb(h)-'updated_at' FROM channel_home_preferences h WHERE provider=$3 AND raw_channel_id=$1 AND $2<>$1),
         'agents',(SELECT COALESCE(jsonb_agg(jsonb_build_object('id',id,'home',default_execution_node_id,'requirements',execution_requirements) ORDER BY id),'[]'::jsonb) FROM {}))",
        crate::db::agents::CHANNEL_AGENTS_SQL
    )))
    .bind(policy_channel).bind(id.raw_channel_id()).bind(id.provider())
    .fetch_one(&mut **tx).await
}

fn published(node: &Value, kind: &str, provider: &str) -> Availability {
    match node["capabilities"]["routing_owner"][kind].as_array() {
        None => Availability::Unknown,
        Some(list) if list.iter().any(|p| p.as_str() == Some(provider)) => Availability::Available,
        Some(_) => Availability::Unavailable,
    }
}

fn routing_owner(node: &Value, provider: &str) -> [Availability; 2] {
    ["control", "rest"].map(|kind| published(node, kind, provider))
}

pub fn direct_worker_ready(node: &Value, provider: &str) -> Option<bool> {
    use crate::services::cluster::intake_worker_capabilities::{
        direct_relay, node_supports_intake_request,
    };
    direct_relay(node).then(|| {
        node_supports_intake_request(node, provider, true)
            && routing_owner(node, provider) == [Availability::Available; 2]
    })
}

pub(crate) async fn read_on_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &OwnerIdentity,
    context: &Context,
) -> Result<Shared, sqlx::Error> {
    channel_custody_lock::lock(tx, id).await?;
    let proof = home_rows(tx, id, &context.policy_channel).await?;
    let owner = super::read_latest_owner_in_tx(tx, id).await?;
    read_observed(tx, id, context, proof, owner).await
}

pub(crate) async fn read_observed(
    tx: &mut Transaction<'_, Postgres>,
    id: &OwnerIdentity,
    context: &Context,
    mut proof: Value,
    owner: Option<OwnerRecordSnapshot>,
) -> Result<Shared, sqlx::Error> {
    let mut context = context.clone();
    let agents = proof["agents"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let (selected, default, conflict) = home_choices(&proof);
    let home = selected.or(default).map(str::to_owned);
    let requirements: Result<Vec<_>, _> = agents
        .iter()
        .map(|agent| ExecutionRequirements::parse(agent["requirements"].clone()))
        .collect();
    if context.fixed
        && owner.as_ref().is_none_or(|o| o.status != "active")
        && let Some(target) = selected.or_else(|| {
            context
                .default_fallback
                .as_deref()
                .map(|base| default.unwrap_or(base))
        })
    {
        context.pair[0] = target.into();
    }
    if let Some(site) = &context.site_home {
        proof["site_home"] = site.clone().into();
    }
    if let Some(fallback) = &context.default_fallback {
        proof["default_fallback"] = fallback.clone().into();
    }
    let (now, nodes): (i64, Value) = sqlx::query_as(
        "SELECT (EXTRACT(EPOCH FROM NOW())*1000)::BIGINT,
         (SELECT COALESCE(jsonb_agg(jsonb_build_object('instance_id',instance_id,'status',CASE WHEN last_heartbeat_at IS NULL THEN NULL WHEN last_heartbeat_at<NOW()-make_interval(secs=>$1::DOUBLE PRECISION) THEN 'offline' ELSE status END,'capabilities',capabilities)),'[]'::jsonb) FROM worker_nodes WHERE instance_id=ANY($2))",
    )
    .bind(context.lease_seconds.max(1) as f64).bind(context.pair.to_vec())
    .fetch_one(&mut **tx).await?;
    let mut availability = [Availability::Unknown; 2];
    for (index, instance) in context.pair.iter().enumerate() {
        let node = nodes
            .as_array()
            .and_then(|nodes| nodes.iter().find(|n| n["instance_id"] == *instance));
        let Some(node) = node else { continue };
        if node["status"] == "offline" {
            availability[index] = Availability::Unavailable;
            continue;
        }
        let Ok(requirements) = &requirements else {
            continue;
        };
        if node["status"] != "online"
            || readiness::evidence(node, now).is_err()
            || node["capabilities"]["execution_readiness"]["providers"]
                .get(id.provider())
                .is_none()
        {
            continue;
        }
        let worker = crate::services::cluster::node_registry::node_supports_intake_request(
            node,
            id.provider(),
            true,
        );
        let ready = readiness::evaluate(node, id.provider(), context.auth_profile.as_deref(), now)
            .eligible
            && requirements.iter().all(|r| r.explain(node, now).is_empty());
        let owner = routing_owner(node, id.provider());
        availability[index] = if !worker || !ready {
            Availability::Unavailable
        } else if owner.contains(&Availability::Unknown) {
            Availability::Unknown
        } else if owner.contains(&Availability::Unavailable) {
            Availability::Unavailable
        } else {
            Availability::Available
        };
    }
    proof["policy_channel"] = context.policy_channel.clone().into();
    proof["auth_profile"] = json!(context.auth_profile);
    let home = if context.fixed {
        proof["o_home"] = context.pair[0].clone().into();
        Some(context.pair[0].clone())
    } else {
        home
    };
    Ok(Shared {
        raw_revision: proof["raw"]["revision"].as_i64().unwrap_or(0),
        context,
        home,
        conflict,
        proof,
        availability,
        owner,
    })
}

#[cfg(any(test, feature = "test-support"))]
#[path = "snapshot_tests.rs"]
pub mod tests;
