//! A shared PG observation is a plan input, never execution permission.
use super::{OwnerIdentity, OwnerRecordSnapshot, fallback, plan::Plan};
use crate::db::channel_custody_lock;
use crate::services::cluster::{
    execution_requirements::ExecutionRequirements, node_registry, readiness,
};
use fallback::{Availability, Held, Home, Target};
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};

#[derive(Clone)]
pub struct Context {
    pub policy_channel: String,
    /// Existing pilot pair, when this observation is for the pilot.
    pub pair: Option<[String; 2]>,
    /// The configured gateway preference for configured placement, or the receiver for the pilot.
    pub gateway: Option<String>,
    pub auth_profile: String,
    pub lease_seconds: i64,
}

impl Context {
    pub(crate) fn configured(policy_channel: &str, auth_profile: &str) -> Self {
        let config = crate::config::snapshot();
        Self {
            policy_channel: policy_channel.into(),
            pair: None,
            gateway: config
                .as_ref()
                .and_then(|config| config.cluster.gateway_preferred_instance_id.as_deref())
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned),
            auth_profile: auth_profile.into(),
            lease_seconds: i64::try_from(super::super::worker_heartbeat_lease_secs())
                .unwrap_or(i64::MAX),
        }
    }
}

pub struct Shared {
    pub context: Context,
    pub home: Option<String>,
    pub proof: Value,
    target: Result<String, Held>,
    pub owner: Option<OwnerRecordSnapshot>,
    pub raw_revision: i64,
}

impl Shared {
    #[cfg(any(test, feature = "test-support"))]
    pub fn target_for_test(&self) -> Target<'_> {
        self.target()
    }

    pub(crate) fn target(&self) -> Target<'_> {
        match &self.target {
            Ok(node) => Target::Selected(node),
            Err(reason) => Target::Held(*reason),
        }
    }
}

fn override_home(value: &Value) -> Option<String> {
    (value["mode"] == "override")
        .then(|| value["home_instance_id"].as_str().map(str::to_owned))
        .flatten()
}

/// Raw override, parent override and agent defaults: the evidence a stored plan keeps.
async fn home_rows(
    tx: &mut Transaction<'_, Postgres>,
    id: &OwnerIdentity,
    policy_channel: &str,
) -> Result<Value, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT jsonb_build_object(
         'raw',(SELECT to_jsonb(h)-'updated_at' FROM channel_home_preferences h WHERE provider=$1 AND raw_channel_id=$2),
         'parent',(SELECT to_jsonb(h)-'updated_at' FROM channel_home_preferences h WHERE provider=$1 AND raw_channel_id=$3 AND $2<>$3),
         'agents',(SELECT COALESCE(jsonb_agg(jsonb_build_object('id',id,'home',default_execution_node_id,'requirements',execution_requirements) ORDER BY id),'[]'::jsonb) FROM agents WHERE discord_channel_id=$3 OR discord_channel_alt=$3 OR discord_channel_cc=$3 OR discord_channel_cdx=$3))",
    )
    .bind(id.provider()).bind(id.raw_channel_id()).bind(policy_channel)
    .fetch_one(&mut **tx).await
}

/// Recheck configured placement under custody before the saved target may receive input.
pub(crate) async fn proof_holds_on_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &OwnerIdentity,
    plan: &Plan,
) -> Result<bool, sqlx::Error> {
    let proof = &plan.home_proof;
    let Some(policy_channel) = proof["policy_channel"].as_str() else {
        return Ok(false);
    };
    if proof.get("gateway_preference").is_some() {
        let Some(auth_profile) = proof["auth_profile"].as_str() else {
            return Ok(false);
        };
        let context = Context::configured(policy_channel, auth_profile);
        let fresh = read_on_tx(tx, id, &context).await?;
        return Ok(fresh.proof == *proof
            && fresh.home.as_deref() == Some(plan.home.as_str())
            && fresh.target() == Target::Selected(&plan.target));
    }
    // Previously stored pilot custody can drain using its original home evidence.
    let home = home_rows(tx, id, policy_channel).await?;
    Ok(["raw", "parent", "agents"]
        .iter()
        .all(|part| home[*part] == proof[*part]))
}

fn configured_target<'a>(
    home: Home<'a>,
    leader: Option<&'a str>,
    availability: impl Fn(&str) -> Availability,
) -> Target<'a> {
    let home = match home {
        Home::Known(home) => home,
        Home::Unknown => return Target::Held(Held::HomeUnknown),
        Home::Conflict => return Target::Held(Held::HomeConflict),
        Home::StorageUnknown => return Target::Held(Held::StorageUnknown),
    };
    match availability(home) {
        Availability::Available => Target::Selected(home),
        Availability::Unknown => Target::Held(Held::AvailabilityUnknown),
        Availability::Unavailable => match leader.filter(|leader| *leader != home) {
            Some(leader) => match availability(leader) {
                Availability::Available => Target::Selected(leader),
                Availability::Unknown => Target::Held(Held::AvailabilityUnknown),
                Availability::Unavailable => Target::Held(Held::NeitherAvailable),
            },
            None => Target::Held(Held::NeitherAvailable),
        },
    }
}

/// Each node publishes its own control/REST providers; the gateway never vouches for another Mac.
fn published(node: &Value, kind: &str, provider: &str) -> Availability {
    match node["capabilities"]["routing_owner"][kind].as_array() {
        None => Availability::Unknown,
        Some(list) if list.iter().any(|p| p.as_str() == Some(provider)) => Availability::Available,
        Some(_) => Availability::Unavailable,
    }
}

/// Control/REST observations come from each node's fresh heartbeat, not gateway ownership.
pub(crate) async fn read_on_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &OwnerIdentity,
    context: &Context,
) -> Result<Shared, sqlx::Error> {
    channel_custody_lock::lock(tx, id).await?;
    let data = home_rows(tx, id, &context.policy_channel).await?;
    let agents = data["agents"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let defaults: std::collections::BTreeSet<Option<String>> = agents
        .iter()
        .map(|agent| agent["home"].as_str().map(str::to_owned))
        .collect();
    let explicit = override_home(&data["raw"]).or_else(|| override_home(&data["parent"]));
    let conflict = explicit.is_none() && defaults.len() > 1;
    let home = if conflict {
        None
    } else {
        explicit
            .or_else(|| defaults.into_iter().next().flatten())
            .or_else(|| {
                context
                    .gateway
                    .as_ref()
                    .filter(|_| context.pair.is_none())
                    .cloned()
            })
    };
    let leader = if context.pair.is_none() {
        node_registry::observed_leader_on_tx(tx).await?
    } else {
        None
    };
    let candidates: Vec<&str> = match &context.pair {
        Some(pair) => pair.iter().map(String::as_str).collect(),
        None => home
            .as_deref()
            .into_iter()
            .chain(leader.as_deref())
            .collect(),
    };
    let (now, nodes): (i64, Value) = sqlx::query_as(
        "SELECT (EXTRACT(EPOCH FROM statement_timestamp())*1000)::BIGINT,
         (SELECT COALESCE(jsonb_agg(jsonb_build_object('instance_id',instance_id,'status',CASE WHEN last_heartbeat_at IS NULL THEN NULL WHEN last_heartbeat_at<statement_timestamp()-make_interval(secs=>$1::DOUBLE PRECISION) THEN 'offline' ELSE status END,'capabilities',capabilities)),'[]'::jsonb) FROM worker_nodes WHERE instance_id=ANY($2))",
    )
    .bind(context.lease_seconds.max(1) as f64)
    .bind(candidates)
    .fetch_one(&mut **tx)
    .await?;
    let requirements: Result<Vec<_>, _> = agents
        .iter()
        .map(|agent| ExecutionRequirements::parse(agent["requirements"].clone()))
        .collect();
    let availability = |instance: &str| {
        let node = nodes.as_array().and_then(|nodes| {
            nodes
                .iter()
                .find(|node| node["instance_id"].as_str() == Some(instance))
        });
        let Some(node) = node else {
            return Availability::Unknown;
        };
        if node["status"] == "offline" {
            return Availability::Unavailable;
        }
        if node["status"] != "online"
            || readiness::evidence(node, now).is_err()
            || requirements.is_err()
        {
            return Availability::Unknown;
        }
        if node["capabilities"]["execution_readiness"]["providers"]
            .get(id.provider())
            .is_none()
        {
            return Availability::Unknown;
        }
        let worker = node_registry::node_supports_intake_request(node, id.provider(), true);
        let ready = readiness::evaluate(node, id.provider(), &context.auth_profile, now).eligible
            && requirements
                .as_ref()
                .is_ok_and(|items| items.iter().all(|r| r.explain(node, now).is_empty()));
        let owner = [
            published(node, "control", id.provider()),
            published(node, "rest", id.provider()),
        ];
        if !worker || !ready {
            Availability::Unavailable
        } else if owner.contains(&Availability::Unknown) {
            Availability::Unknown
        } else if owner.contains(&Availability::Unavailable) {
            Availability::Unavailable
        } else {
            Availability::Available
        }
    };
    let home_evidence = if conflict {
        Home::Conflict
    } else {
        home.as_deref().map_or(Home::Unknown, Home::Known)
    };
    let target = match &context.pair {
        Some([a, b]) => fallback::choose_target(&fallback::Snapshot {
            home: home_evidence,
            pair: [a, b],
            availability: [availability(a), availability(b)],
            gateway: context.gateway.as_deref(),
        }),
        None => configured_target(home_evidence, leader.as_deref(), availability),
    };
    let target = match target {
        Target::Selected(node) => Ok(node.to_owned()),
        Target::Held(reason) => Err(reason),
    };
    let mut proof = json!({"raw":data["raw"],"parent":data["parent"],"agents":data["agents"],
        "policy_channel":context.policy_channel,"auth_profile":context.auth_profile});
    if context.pair.is_none() {
        proof["gateway_preference"] = json!(context.gateway);
    }
    Ok(Shared {
        raw_revision: data["raw"]["revision"].as_i64().unwrap_or(0),
        context: context.clone(),
        home,
        proof,
        target,
        owner: super::read_latest_owner_in_tx(tx, id).await?,
    })
}

#[cfg(any(test, feature = "test-support"))]
#[path = "snapshot_tests.rs"]
pub mod tests;
