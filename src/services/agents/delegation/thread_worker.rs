use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction};

use super::{
    DelegationTerms, PUBLISH_WINDOW_HOURS, Refusal, TARGET_AUDIT_TYPE, TARGET_PREFIX,
    recorded_target, target_entity,
};

pub fn runs_in_own_thread(delegation: bool, requester_agent: &str, worker_agent: &str) -> bool {
    delegation && requester_agent.trim() == worker_agent.trim()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadWorker {
    pub thread: u64,
    pub parent: u64,
}

pub async fn reuse_thread_worker(
    route: &mut Transaction<'_, Postgres>,
    metadata: Option<&Value>,
    terms: &DelegationTerms,
) -> Result<Option<ThreadWorker>, String> {
    let Some(origin) = target_entity(metadata, true) else {
        return Ok(None);
    };
    let recorded: Option<(String, i64)> = sqlx::query_as(
        "UPDATE audit_logs
            SET detail = $3 || jsonb_build_object('thread_parent', detail->'thread_parent')
          WHERE entity_type = $1 AND entity_id = $2 AND detail ? 'thread_parent'
         RETURNING action, (detail->>'thread_parent')::BIGINT",
    )
    .bind(TARGET_AUDIT_TYPE)
    .bind(origin)
    .bind(sqlx::types::Json(terms))
    .fetch_optional(&mut **route)
    .await
    .map_err(|error| format!("read delegation thread worker failed: {error}"))?;
    Ok(recorded.and_then(|(action, parent)| {
        Some(ThreadWorker {
            thread: recorded_target(&action)?,
            parent: u64::try_from(parent).ok()?,
        })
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

async fn has_unfinished_worker(pool: &PgPool, agent: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM audit_logs a
          WHERE a.entity_type = $1 AND a.detail ? 'thread_parent'
            AND a.detail->>'requester_agent' = $2
            AND a.timestamp > NOW() - make_interval(hours => $3)
            AND NOT EXISTS (SELECT 1 FROM turns t
                 WHERE t.consumed_origin_ids @> ARRAY[a.entity_id]::TEXT[]
                   AND t.terminal_outcome IS NOT NULL))",
    )
    .bind(TARGET_AUDIT_TYPE)
    .bind(agent)
    .bind(PUBLISH_WINDOW_HOURS)
    .fetch_one(pool)
    .await
}

fn turn_channel(turn_id: &str) -> Option<u64> {
    let (channel, _) = turn_id.trim().strip_prefix("discord:")?.split_once(':')?;
    channel.parse().ok()
}

pub async fn refuse_worker_delegation(
    pool: &PgPool,
    requester_agent: &str,
    requester_channel: Option<u64>,
    parent_turn_id: Option<&str>,
) -> Result<(), Refusal> {
    let unavailable = |error: sqlx::Error| {
        tracing::warn!(%error, "delegation requester could not be checked");
        (503, "delegation_state_unavailable")
    };
    let named = [requester_channel, parent_turn_id.and_then(turn_channel)];
    for channel in named.into_iter().flatten() {
        if is_thread_worker(pool, channel).await.map_err(unavailable)? {
            return Err((403, "delegation_worker_cannot_delegate"));
        }
    }
    if requester_channel.is_none()
        && has_unfinished_worker(pool, requester_agent.trim())
            .await
            .map_err(unavailable)?
    {
        return Err((409, "requester_channel_id_required"));
    }
    Ok(())
}
