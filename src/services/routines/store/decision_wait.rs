use sha2::{Digest, Sha256};
use sqlx::PgExecutor;

use super::*;
use crate::db::decisions::discussion::{Ending, end_if_decided};
use crate::db::decisions::requests::{NewRequest, Scope};
use crate::domain::decision_options::{self, Recipient};
use crate::services::routines::action::DecisionAsk;

const REJECT: &str = "reject";

pub(super) async fn decision_answer<'e>(
    db: impl PgExecutor<'e>,
    run_id: &str,
) -> Result<Option<Value>> {
    let answer = sqlx::query_scalar(
        "SELECT jsonb_build_object('option_key', o.option_key, 'label',
                   CASE WHEN e.request_id IS NOT NULL THEN COALESCE(o.label, '모두 제외') END)
                || (asked.result_json -> 'decision')
         FROM routine_runs me
         JOIN routine_runs asked ON asked.routine_id = me.routine_id
          AND asked.started_at < me.started_at
          AND asked.decision_request_id IS NOT NULL
          AND asked.status IN ('succeeded', 'skipped')
         LEFT JOIN decision_input_events e
           ON e.request_id = asked.decision_request_id AND e.kind = 'selection'
         LEFT JOIN decision_options o
           ON o.request_id = e.request_id AND o.ordinal = ANY(e.option_ordinals)
         WHERE me.id = $1
           AND NOT EXISTS (
               SELECT 1 FROM routine_runs used
               WHERE used.routine_id = me.routine_id AND used.id <> me.id
                 AND used.started_at > asked.started_at
                 AND used.status IN ('succeeded', 'skipped', 'paused')
                 AND COALESCE(used.run_spec ->> 'source', '') <> 'hook')
         ORDER BY asked.started_at DESC LIMIT 1",
    )
    .bind(run_id)
    .fetch_optional(db)
    .await?;
    Ok(answer)
}

impl RoutineStore {
    pub(in crate::services::routines) async fn decision_answer(
        &self,
        run_id: &str,
    ) -> Result<Option<Value>> {
        decision_answer(self.pool(), run_id).await
    }

    pub(in crate::services::routines) async fn pause_for_decision(
        &self,
        run_id: &str,
        (agent_id, channel_id): (&str, u64),
        ask: &DecisionAsk,
        saved: (Option<Value>, Option<Value>),
        last_result: Option<&str>,
    ) -> Result<bool> {
        let request_ref = format!("routine:{run_id}");
        let title = ask.title.trim();
        let options =
            decision_options::stored_options(&ask.options, false).map_err(anyhow::Error::msg)?;
        if !decision_options::fits([title, &ask.context, agent_id, &request_ref], &ask.options) {
            return Err(anyhow!("decision_post_too_long"));
        }
        let digest = |text: String| hex::encode(Sha256::digest(text));
        let mut payload = vec![
            json!(agent_id),
            json!(channel_id),
            json!(request_ref),
            json!(title),
            json!(ask.context),
            json!(options),
        ];
        let recipient = ask
            .recipient
            .as_ref()
            .and_then(Recipient::specified)
            .map(Recipient::value);
        let direct = matches!(ask.recipient, Some(Recipient::Direct { .. }));
        if let Some(recipient) = recipient {
            payload.push(json!({ "recipient": recipient }));
            if direct {
                payload.push(json!({ "dm_only": true }));
            }
        }
        let decision = NewRequest {
            agent_id,
            logical_channel_id: channel_id,
            target_channel_id: channel_id,
            request_ref: &request_ref,
            idempotency_key: run_id,
            payload_sha256: &digest(Value::Array(payload).to_string()),
            capability_sha256: &digest(Uuid::new_v4().to_string()),
            title,
            context: &ask.context,
            images: &[],
            uploads: &[],
            options: &options,
            multiple: false,
            record_only: true,
            blocking: false,
            expires_at: Some(ask.expires_at),
            campaign_wait: None,
            recipient,
            stage_run_id: None,
            scope: if direct { Scope::Dm } else { Scope::Forum },
        };
        self.pause_run(run_id, saved, last_result, Some(&decision))
            .await
    }

    pub async fn settle_decision_waits(&self) -> Result<u64> {
        let due: Vec<Uuid> = sqlx::query_scalar(
            "SELECT r.request_id FROM decision_requests r
             CROSS JOIN LATERAL (
                 SELECT EXISTS (SELECT 1 FROM decision_input_events e
                                WHERE e.request_id = r.request_id AND e.kind = 'selection') AS chosen,
                        EXISTS (SELECT 1 FROM routine_runs rr
                                WHERE rr.decision_request_id = r.request_id
                                  AND rr.status = 'paused') AS waiting,
                        EXISTS (SELECT 1 FROM decision_publication_status p
                                WHERE p.request_id = r.request_id
                                  AND p.state = 'post_failed') AS post_failed) s
             WHERE r.expires_at IS NOT NULL
               AND ((s.waiting AND (s.chosen OR s.post_failed OR r.closed_at IS NOT NULL))
                    OR (r.closed_at IS NULL AND NOT s.chosen
                        AND r.expires_at <= clock_timestamp()))
             ORDER BY r.created_at",
        )
        .fetch_all(self.pool())
        .await?;
        let mut settled = 0;
        for id in due {
            match self.settle_decision_wait(id).await {
                Ok(ended) => settled += u64::from(ended),
                Err(error) => tracing::warn!(%id, %error, "routine decision wait not settled"),
            }
        }
        Ok(settled)
    }

    async fn settle_decision_wait(&self, id: Uuid) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let Some(ending) = end_if_decided(&mut tx, id).await? else {
            return Ok(false);
        };
        let outcome = match ending {
            Ending::Chosen { key, .. } if key.as_deref() == Some(REJECT) => "rejected",
            Ending::Chosen { .. } => "selected",
            Ending::PostFailed => "post_failed",
            Ending::Expired => "expired",
            Ending::Closed => "rejected",
        };
        let selected = outcome == "selected";
        let reason = (!selected).then(|| format!("decision_{outcome}"));
        let mut result = json!({"decision": {
            "source": "decision", "outcome": outcome,
            "request_id": id,
        }});
        if let Some(reason) = &reason {
            result["reason"] = json!(reason);
        }
        let waiting: Option<(String, DateTime<Utc>)> = sqlx::query_as(
            "UPDATE routine_runs
             SET status = $2, finished_at = NOW(), updated_at = NOW(),
                 result_json = CASE WHEN result_json IS NULL THEN '{}'::jsonb
                                    WHEN jsonb_typeof(result_json) = 'object' THEN result_json
                                    ELSE jsonb_build_object('result', result_json) END || $3
             WHERE decision_request_id = $1 AND status = 'paused'
             RETURNING routine_id, started_at",
        )
        .bind(id)
        .bind(if selected { "succeeded" } else { "skipped" })
        .bind(result)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((routine_id, started_at)) = &waiting {
            sqlx::query(
                "UPDATE routines r
                 SET status = 'enabled', pause_reason = NULL, updated_at = NOW(),
                     next_due_at = CASE WHEN $3 THEN NOW() ELSE next_due_at END,
                     last_result = COALESCE($4, last_result)
                 WHERE r.id = $1 AND r.status = 'paused' AND r.pause_reason = $5
                   AND NOT EXISTS (SELECT 1 FROM routine_runs later
                                   WHERE later.routine_id = r.id AND later.started_at > $2)",
            )
            .bind(routine_id)
            .bind(started_at)
            .bind(selected)
            .bind(reason)
            .bind(PAUSE_REASON_DECISION)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(waiting.is_some())
    }
}
