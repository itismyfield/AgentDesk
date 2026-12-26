use super::{OwnerIdentity, OwnerRecordSnapshot, fallback};
use crate::db::channel_custody_lock;
use crate::services::cluster::{execution_requirements::ExecutionRequirements, readiness};
use fallback::{Availability, Home, Target};
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};

#[derive(Clone)]
pub struct Context {
    pub policy_channel: String,
    pub(crate) fixed: bool,
    pub(crate) selected: bool,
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
        let [base, gateway] = self.context.pair.each_ref();
        let selected = self.context.selected;
        let pair = [
            self.home
                .as_deref()
                .filter(|_| selected)
                .unwrap_or(base.as_str()),
            gateway.as_str(),
        ];
        if selected && pair[0] == pair[1] && !self.availability[0].is_available() {
            return Target::Held(fallback::Held::AvailabilityUnknown);
        }
        let home = if self.conflict {
            Home::Conflict
        } else {
            self.home.as_deref().map_or(Home::Unknown, Home::Known)
        };
        let target = fallback::choose_target(&fallback::Snapshot {
            fixed: if selected {
                pair[0] == pair[1]
            } else {
                self.context.fixed
            },
            home,
            pair,
            availability: self.availability,
            gateway: self.context.gateway.as_deref(),
        });
        if selected
            && let Target::Selected(node) = target
            && self.proof.get("parent_owner").is_some()
            && self.proof["parent_owner"].as_str() != Some(node)
        {
            return Target::Held(fallback::Held::OwnershipPending);
        }
        target
    }
}

fn override_home(value: &Value) -> Option<String> {
    (value["mode"] == "override")
        .then(|| value["home_instance_id"].as_str().map(str::to_owned))
        .flatten()
}

pub(super) async fn home_rows(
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

fn published(node: &Value, kind: &str, provider: &str) -> Availability {
    match node["capabilities"]["routing_owner"][kind].as_array() {
        None => Availability::Unknown,
        Some(list) if list.iter().any(|p| p.as_str() == Some(provider)) => Availability::Available,
        Some(_) => Availability::Unavailable,
    }
}

pub(crate) async fn read_on_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &OwnerIdentity,
    context: &Context,
) -> Result<Shared, sqlx::Error> {
    channel_custody_lock::lock(tx, id).await?;
    read_without_custody(tx, id, context).await
}

pub(crate) async fn read_without_custody(
    tx: &mut Transaction<'_, Postgres>,
    id: &OwnerIdentity,
    context: &Context,
) -> Result<Shared, sqlx::Error> {
    let home = home_rows(tx, id, &context.policy_channel).await?;
    let parent = context.policy_channel != id.raw_channel_id();
    let explicit = if context.selected && parent {
        override_home(&home["parent"])
    } else {
        override_home(&home["raw"]).or_else(|| override_home(&home["parent"]))
    };
    let mut pair = context.pair.clone();
    if context.selected
        && let Some(selected) = explicit.as_ref()
    {
        pair[0] = selected.clone();
    }
    let (now, nodes): (i64, Value) = sqlx::query_as(
        "SELECT (EXTRACT(EPOCH FROM NOW())*1000)::BIGINT,
         (SELECT COALESCE(jsonb_agg(jsonb_build_object('instance_id',instance_id,'status',CASE WHEN last_heartbeat_at IS NULL THEN NULL WHEN last_heartbeat_at<NOW()-make_interval(secs=>$1::DOUBLE PRECISION) THEN 'offline' ELSE status END,'capabilities',capabilities)),'[]'::jsonb) FROM worker_nodes WHERE instance_id=ANY($2))",
    )
    .bind(context.lease_seconds.max(1) as f64).bind(pair.to_vec())
    .fetch_one(&mut **tx).await?;
    let mut data = home;
    data["nodes"] = nodes;
    let agents = data["agents"].as_array().cloned().unwrap_or_default();
    let defaults: std::collections::BTreeSet<Option<String>> = agents
        .iter()
        .map(|agent| agent["home"].as_str().map(str::to_owned))
        .collect();
    let conflict = explicit.is_none() && defaults.len() > 1;
    let home = explicit.clone().or_else(|| {
        (!conflict)
            .then(|| defaults.into_iter().next().flatten())
            .flatten()
    });
    let requirements: Result<Vec<_>, _> = agents
        .iter()
        .map(|agent| ExecutionRequirements::parse(agent["requirements"].clone()))
        .collect();
    let mut availability = [Availability::Unknown; 2];
    for (index, instance) in pair.iter().enumerate() {
        let node = data["nodes"]
            .as_array()
            .and_then(|nodes| nodes.iter().find(|n| n["instance_id"] == *instance));
        let Some(node) = node else { continue };
        if context.selected
            && !matches!(
                id.raw_channel_id().parse().ok().map(|channel| {
                    crate::services::session_host::thread_host::node_endpoint(channel, instance)
                }),
                Some(crate::services::session_host::thread_host::PolicyHost::Hosted { .. })
            )
            || node["status"] == "offline"
        {
            availability[index] = Availability::Unavailable;
            continue;
        }
        if node["status"] != "online"
            || readiness::evidence(node, now).is_err()
            || requirements.is_err()
        {
            continue;
        }
        if node["capabilities"]["execution_readiness"]["providers"]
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
            && requirements
                .as_ref()
                .is_ok_and(|items| items.iter().all(|r| r.explain(node, now).is_empty()));
        let owner = [
            published(node, "control", id.provider()),
            published(node, "rest", id.provider()),
        ];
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
    let mut proof = json!({"raw":data["raw"],"parent":data["parent"],"agents":data["agents"],
        "policy_channel":context.policy_channel,"auth_profile":context.auth_profile});
    let home = if context.selected {
        proof["o_home"] = context.pair[0].clone().into();
        proof["o_gateway"] = context.gateway.clone().into();
        if parent {
            let identity = OwnerIdentity::new(id.provider(), &context.policy_channel);
            proof["parent_owner"] = super::read_latest_owner_in_tx(tx, &identity)
                .await?
                .filter(|row| row.status == "active")
                .map(|row| row.owner_instance_id)
                .into();
        }
        Some(pair[0].clone())
    } else if context.fixed {
        proof["o_home"] = context.pair[0].clone().into();
        Some(context.pair[0].clone())
    } else {
        home
    };
    Ok(Shared {
        raw_revision: data["raw"]["revision"].as_i64().unwrap_or(0),
        context: context.clone(),
        home,
        conflict: conflict && !context.selected,
        proof,
        availability,
        owner: super::read_latest_owner_in_tx(tx, id).await?,
    })
}

#[cfg(any(test, feature = "test-support"))]
#[path = "snapshot_tests.rs"]
pub mod tests;
