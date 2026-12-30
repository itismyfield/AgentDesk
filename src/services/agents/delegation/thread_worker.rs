use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};

use super::{
    DelegationTerms, Refusal, TARGET_AUDIT_TYPE, TARGET_PREFIX, recorded_target, target_entity,
};

pub fn runs_in_own_thread(delegation: bool, requester_agent: &str, worker_agent: &str) -> bool {
    delegation && requester_agent.trim() == worker_agent.trim()
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct ThreadWorker {
    pub thread: u64,
    pub parent: u64,
    pub terms: DelegationTerms,
}

pub async fn reuse_thread_worker(
    route: &mut Transaction<'_, Postgres>,
    metadata: Option<&Value>,
) -> Result<Option<ThreadWorker>, Refusal> {
    let Some(origin) = target_entity(metadata, true) else {
        return Ok(None);
    };
    let recorded: Option<(String, Option<sqlx::types::Json<DelegationTerms>>)> = sqlx::query_as(
        "SELECT action, detail FROM audit_logs WHERE entity_type = $1 AND entity_id = $2 ORDER BY id LIMIT 1",
    )
    .bind(TARGET_AUDIT_TYPE)
    .bind(origin)
    .fetch_optional(&mut **route)
    .await
    .map_err(|_| (503, "delegation_state_unavailable"))?;
    let Some((action, terms)) = recorded else {
        return Ok(None);
    };
    let conflict = (409, "delegation_target_conflict");
    let terms = terms.ok_or(conflict)?.0;
    let thread = recorded_target(&action)
        .filter(|id| *id != 0)
        .ok_or(conflict)?;
    let parent = terms
        .thread_parent
        .filter(|id| *id != 0 && *id != thread)
        .ok_or(conflict)?;
    Ok(Some(ThreadWorker {
        thread,
        parent,
        terms,
    }))
}

pub async fn is_thread_worker(pool: &PgPool, channel: u64) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM audit_logs
          WHERE entity_type = $1 AND action = $2 AND detail ? 'thread_parent')",
    )
    .bind(TARGET_AUDIT_TYPE)
    .bind(format!("{TARGET_PREFIX}{channel}"))
    .fetch_one(pool)
    .await
}

pub fn key_hash(key: &str) -> String {
    hex::encode(Sha256::digest(key))
}

pub async fn worker_channels(
    pool: &PgPool,
    agent: &str,
    channel: u64,
    requester_key: Option<&str>,
) -> Result<Vec<u64>, Refusal> {
    let targets: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT action FROM audit_logs
          WHERE entity_type = $1 AND detail ? 'thread_parent'
            AND detail->>'requester_agent' = $2
            AND COALESCE($3 <> (SELECT issued.detail->>'requester_key' FROM audit_logs issued
              WHERE issued.entity_type = $1 AND issued.detail->>'requester_agent' = $2
                AND issued.detail->>'requester_channel' = $4 AND issued.detail ? 'requester_key'
              ORDER BY issued.id DESC LIMIT 1), TRUE)",
    )
    .bind(TARGET_AUDIT_TYPE)
    .bind(agent.trim())
    .bind(requester_key.map(key_hash))
    .bind(channel.to_string())
    .fetch_all(pool)
    .await
    .map_err(|_| (503, "delegation_state_unavailable"))?;
    Ok(targets
        .iter()
        .filter_map(|action| recorded_target(action))
        .filter(|id| *id != 0)
        .collect())
}
