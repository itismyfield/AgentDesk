use super::*;
use chrono::{DateTime, Utc};

pub fn fingerprint(prompt: &str) -> String {
    hex::encode(Sha256::digest(
        prompt.trim().replace("\r\n", "\n").replace('\r', "\n"),
    ))
}

pub async fn stop(
    pool: &PgPool,
    origin: &str,
    user: impl std::fmt::Display,
) -> sqlx::Result<Option<DateTime<Utc>>> {
    let until = sqlx::query_scalar(
        "UPDATE audit_logs SET detail=(detail-'next_check_at_ms'-'overdue') ||
            jsonb_build_object('user_stopped_at',clock_timestamp(),'dirty',true)
         WHERE id=(SELECT id FROM audit_logs WHERE entity_type='delegation_target'
            AND entity_id IN ($1,$2) ORDER BY id LIMIT 1)
           AND NOT detail ? 'user_stopped_at'
         RETURNING (detail->>'user_stopped_at')::timestamptz + interval '24 hours'",
    )
    .bind(origin)
    .bind(receipt_reference(origin))
    .fetch_optional(pool)
    .await?;
    tracing::info!(%user, ?until, "user stopped a delegation");
    Ok(until)
}

pub(super) async fn expire(pool: &PgPool, key: &str) -> sqlx::Result<Option<Value>> {
    sqlx::query_scalar(
        "UPDATE audit_logs SET detail=detail || jsonb_build_object('dirty',true,
              'user_released_at',(detail->>'user_stopped_at')::timestamptz + interval '24 hours')
         WHERE entity_type='delegation_target' AND entity_id=$1
           AND NOT detail ? 'user_released_at'
           AND (detail->>'user_stopped_at')::timestamptz + interval '24 hours' <= clock_timestamp()
         RETURNING detail->'user_released_at'",
    )
    .bind(key)
    .fetch_optional(pool)
    .await
}

pub struct Admission(Vec<i64>);

impl Admission {
    pub async fn check(
        pool: &PgPool,
        requester: &str,
        prompt: &str,
        identities: [Option<&str>; 2],
        human: Option<DateTime<Utc>>,
        restart: Option<&str>,
    ) -> anyhow::Result<Self> {
        let ids: Vec<_> = identities
            .into_iter()
            .flatten()
            .map(str::trim)
            .flat_map(|id| [id.to_owned(), receipt_reference(id)])
            .collect();
        let rows: Vec<(i64,String,DateTime<Utc>)> = sqlx::query_as(
            "SELECT id,entity_id,(detail->>'user_stopped_at')::timestamptz FROM audit_logs
             WHERE entity_type='delegation_target' AND detail ? 'user_stopped_at'
               AND NOT detail ? 'user_released_at'
               AND (detail->>'user_stopped_at')::timestamptz + interval '24 hours' > clock_timestamp()
               AND (entity_id=ANY($1) OR (detail->>'requester_agent'=$2 AND detail->>'request_hash'=$3))
             ORDER BY 3 DESC")
            .bind(ids).bind(requester.trim()).bind(fingerprint(prompt)).fetch_all(pool).await?;
        if let Some(key) = restart {
            anyhow::ensure!(
                rows.iter().any(|(_, k, _)| k == key),
                "이 위임은 이미 쉬는 시간이 끝났어요."
            );
        } else if let Some((_, _, at)) = rows.first()
            && human.is_none_or(|message| message <= *at)
        {
            return Err(
                crate::domain::human_input::UserStopped(*at + chrono::Duration::hours(24)).into(),
            );
        }
        Ok(Self(rows.into_iter().map(|(id, _, _)| id).collect()))
    }

    pub async fn accepted(self, pool: &PgPool) -> sqlx::Result<()> {
        if !self.0.is_empty() {
            let keys: Vec<String> = sqlx::query_scalar(
                "UPDATE audit_logs SET detail=detail ||
                jsonb_build_object('user_released_at',clock_timestamp(),'dirty',true)
                WHERE id=ANY($1) AND NOT detail ? 'user_released_at' RETURNING entity_id",
            )
            .bind(self.0)
            .fetch_all(pool)
            .await?;
            if let Err(error) =
                crate::db::chat_cards::clear_finished_handoffs(pool, Some(&keys)).await
            {
                tracing::warn!(%error,"delegation handoff cleanup deferred");
            }
        }
        Ok(())
    }
}

pub async fn keep_request(
    pool: &PgPool,
    d: &Delegation,
    message: &str,
    parent: Option<u64>,
    body: Value,
) -> anyhow::Result<()> {
    crate::db::chat_cards::publish(
        pool,
        &d.origin.reference(),
        (d.origin.requester_channel, parent, message.parse()?),
        (&d.origin.worker_agent, d.requester_provider.as_str()),
        json!({"handoff": body}),
    )
    .await?;
    Ok(())
}
