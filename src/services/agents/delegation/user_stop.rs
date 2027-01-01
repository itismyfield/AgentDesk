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
         RETURNING (detail->>'user_stopped_at')::timestamptz + interval '24 hours', pg_notify('adk_delegation_result','')",
    )
    .bind(origin)
    .bind(receipt_reference(origin))
    .fetch_optional(pool)
    .await?;
    tracing::info!(%user, ?until, "user stopped a delegation");
    Ok(until)
}

pub struct Admission(Vec<i64>);

impl Admission {
    pub async fn check(
        pool: &PgPool,
        terms: &DelegationTerms,
        worker: &str,
        identities: [Option<&str>; 2],
        human: Option<DateTime<Utc>>,
        restart: Option<&str>,
    ) -> anyhow::Result<Self> {
        let ids: Vec<_> = identities
            .into_iter()
            .flatten()
            .chain(restart)
            .map(str::trim)
            .flat_map(|id| [id.to_owned(), receipt_reference(id)])
            .collect();
        let rows: Vec<(i64,String,DateTime<Utc>,bool)> = sqlx::query_as(
            "SELECT id,entity_id,(detail->>'user_stopped_at')::timestamptz,
               (detail->>'user_stopped_at')::timestamptz + interval '24 hours' > clock_timestamp()
             FROM audit_logs
             WHERE entity_type='delegation_target' AND detail ? 'user_stopped_at'
               AND NOT detail ? 'user_released_at'
               AND (entity_id IS DISTINCT FROM $6 OR detail->>'phase' IS DISTINCT FROM 'success')
               AND (entity_id=ANY($1) OR (detail->>'requester_agent'=$2 AND detail->>'request_hash'=$3
                 AND ((detail->>'user_stopped_at')::timestamptz + interval '24 hours' > clock_timestamp()
                      OR EXISTS (SELECT FROM discord_chat_cards c WHERE c.card_token=audit_logs.entity_id
                          AND c.channel_id=$4 AND c.agent_id=$5 AND c.snapshot ? 'handoff'))))
             ORDER BY 3 DESC")
            .bind(ids).bind(terms.requester_agent.as_deref()).bind(&terms.request_hash)
            .bind(terms.requester_channel as i64).bind(worker).bind(restart).fetch_all(pool).await?;
        if let Some(key) = restart {
            let (id, _, at, _) = rows
                .iter()
                .find(|(_, k, _, _)| k == key)
                .ok_or_else(|| anyhow::anyhow!("restart_changed"))?;
            anyhow::ensure!(
                !rows
                    .iter()
                    .any(|(other, _, since, active)| other != id && *active && since >= at),
                "restart_newer_stop"
            );
            return Ok(Self(vec![*id]));
        }
        if let Some((_, _, at, true)) = rows.first()
            && human.is_none_or(|message| message <= *at)
        {
            return Err(
                crate::domain::human_input::UserStopped(*at + chrono::Duration::hours(24)).into(),
            );
        }
        Ok(Self(rows.into_iter().map(|(id, _, _, _)| id).collect()))
    }

    pub async fn accepted(self, pool: &PgPool) -> sqlx::Result<()> {
        if !self.0.is_empty() {
            let keys: Vec<String> = sqlx::query_scalar(
                "UPDATE audit_logs SET detail=detail ||
                jsonb_build_object('user_released_at',clock_timestamp(),'dirty',true)
                WHERE id=ANY($1) AND NOT detail ? 'user_released_at'
                RETURNING entity_id, pg_notify('adk_delegation_result','')",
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
