//! Native identity recorded by one exact PG owner generation.

use super::OwnerIdentity;
use crate::domain::host_observation::HostKind;
use serde_json::Value;
use sqlx::PgPool;

#[derive(Debug, PartialEq, Eq)]
pub struct NativeRecord {
    pub identity: OwnerIdentity,
    pub executor: String,
    pub kind: HostKind,
    pub owner: String,
    pub root: String,
    pub nonce: String,
}

/// Reads a generation's last binding, or its original adoption before its first delivery.
pub async fn native_of(
    pool: &PgPool,
    identity: &OwnerIdentity,
    executor: &str,
    generation: i64,
) -> Result<Option<NativeRecord>, sqlx::Error> {
    let binding = sqlx::query_scalar::<_, Option<Value>>(
        "SELECT COALESCE((
             SELECT r.replay_preserved #> '{projection,binding}'
             FROM intake_outbox d JOIN intake_outbox r ON r.id=d.routing_receipt_id
             WHERE d.provider=o.provider AND d.channel_id=o.raw_channel_id
               AND d.owner_instance_id=o.owner_instance_id AND d.owner_generation=o.generation
               AND r.replay_preserved #> '{projection,binding}' IS NOT NULL
             ORDER BY d.id DESC LIMIT 1
         ), o.routing_adoption->'binding')
         FROM intake_session_owners o
         WHERE o.provider=$1 AND o.raw_channel_id=$2 AND o.owner_instance_id=$3 AND o.generation=$4",
    )
    .bind(identity.provider())
    .bind(identity.raw_channel_id())
    .bind(executor)
    .bind(generation)
    .fetch_optional(pool)
    .await?
    .flatten();
    let Some(binding) = binding else {
        return Ok(None);
    };
    let field = |name: &str| {
        binding[name]
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .ok_or_else(|| sqlx::Error::Protocol(format!("native binding missing {name}")))
    };
    let kind = HostKind::from_persisted(field("host")?)
        .ok_or_else(|| sqlx::Error::Protocol("unrecognized native host kind".into()))?;
    if binding.get("endpoint").is_some() && binding["endpoint"].as_str() != Some(executor) {
        return Err(sqlx::Error::Protocol(
            "native binding names another executor".into(),
        ));
    }
    Ok(Some(NativeRecord {
        identity: identity.clone(),
        executor: executor.into(),
        kind,
        owner: field("owner")?.into(),
        root: field("root")?.into(),
        nonce: field("execution_nonce")?.into(),
    }))
}
