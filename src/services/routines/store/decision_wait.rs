use anyhow::{Result, anyhow};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use super::{ClaimedRoutineRun, RoutineStore};
use crate::db::decisions::discussion;
use crate::db::decisions::requests::{self, NewRequest, OptionRow, REJECT_KEY};

pub const PAUSE_REASON_DECISION: &str = "decision";

pub struct DecisionWait {
    pub agent_id: String,
    pub channel_id: u64,
    pub request_ref: String,
    pub title: String,
    pub context: String,
    pub options: Vec<OptionRow>,
    pub expires_at: DateTime<Utc>,
}

impl DecisionWait {
    pub(super) async fn store(&self, tx: &mut Transaction<'_, Postgres>) -> Result<Uuid> {
        let digest = |text: &str| hex::encode(Sha256::digest(text.as_bytes()));
        let payload = json!([
            self.agent_id,
            self.channel_id,
            self.request_ref,
            self.title,
            self.context,
            self.options,
            true
        ]);
        let new = NewRequest {
            agent_id: &self.agent_id,
            logical_channel_id: self.channel_id,
            target_channel_id: self.channel_id,
            request_ref: &self.request_ref,
            idempotency_key: &self.request_ref,
            payload_sha256: &digest(&payload.to_string()),
            capability_sha256: &digest(&self.request_ref),
            title: &self.title,
            context: &self.context,
            images: &[],
            uploads: &[],
            options: &self.options,
            record_only: true,
            expires_at: Some(self.expires_at),
            campaign_wait: None,
        };
        let stored = requests::create_on_tx(tx, &new).await?;
        stored.ok_or_else(|| anyhow!("decision request {} already exists", self.request_ref))
    }
}

impl RoutineStore {
    pub async fn settle_decision_waits(&self) -> Result<u64> {
        discussion::close_expired(self.pool()).await?;
        let settled: i64 = sqlx::query_scalar(
            r#"
            WITH answered AS (
                SELECT rr.id, rr.routine_id,
                       CASE WHEN s.event_id IS NULL AND q.closed_at IS NOT NULL THEN 'expired'
                            WHEN s.event_id IS NULL THEN 'post_failed'
                            WHEN o.option_key = $1 THEN 'rejected'
                            ELSE 'selected' END AS outcome,
                       NOT EXISTS (SELECT 1 FROM routine_runs later
                                   WHERE later.routine_id = rr.routine_id
                                     AND later.started_at > rr.started_at) AS latest
                FROM routine_runs rr
                JOIN routines r ON r.id = rr.routine_id
                JOIN decision_requests q ON q.request_id = rr.decision_request_id
                LEFT JOIN decision_publications p ON p.request_id = q.request_id
                LEFT JOIN decision_input_events s
                       ON s.request_id = q.request_id AND s.kind = 'selection'
                LEFT JOIN decision_options o
                       ON o.request_id = q.request_id AND o.ordinal = s.option_ordinal
                WHERE rr.status = 'paused'
                  AND (s.event_id IS NOT NULL OR q.closed_at IS NOT NULL
                       OR p.state = 'post_failed')
                FOR UPDATE OF rr, r
            ), resumed AS (
                UPDATE routines r
                SET status = 'enabled', pause_reason = NULL, updated_at = NOW(),
                    next_due_at = CASE WHEN answered.outcome = 'selected' THEN NOW() END
                FROM answered
                WHERE r.id = answered.routine_id AND answered.latest
                  AND r.status = 'paused' AND r.pause_reason = $2
                  AND r.in_flight_run_id IS NULL
            ), ended AS (
                UPDATE routine_runs rr
                SET status = CASE answered.outcome WHEN 'selected' THEN 'succeeded'
                                                   ELSE 'skipped' END,
                    result_json = CASE WHEN jsonb_typeof(rr.result_json) = 'object'
                                       THEN rr.result_json ELSE '{}'::jsonb END
                                  || jsonb_build_object('reason', 'decision_' || answered.outcome),
                    updated_at = NOW()
                FROM answered WHERE rr.id = answered.id
                RETURNING rr.id
            )
            SELECT COUNT(*) FROM ended
            "#,
        )
        .bind(REJECT_KEY)
        .bind(PAUSE_REASON_DECISION)
        .fetch_one(self.pool())
        .await
        .map_err(|e| anyhow!("settle routine decision waits: {e}"))?;
        Ok(settled as u64)
    }

    pub(in crate::services::routines) async fn decision_answer(
        &self,
        claimed: &ClaimedRoutineRun,
    ) -> Result<Option<Value>> {
        sqlx::query_scalar(
            r#"
            SELECT jsonb_strip_nulls(jsonb_build_object(
                       'source', 'decision',
                       'outcome', replace(w.result_json->>'reason', 'decision_', ''),
                       'option_key', o.option_key, 'label', o.label,
                       'request_id', w.decision_request_id))
            FROM routine_runs w
            LEFT JOIN decision_input_events s
                   ON s.request_id = w.decision_request_id AND s.kind = 'selection'
            LEFT JOIN decision_options o
                   ON o.request_id = s.request_id AND o.ordinal = s.option_ordinal
            WHERE w.routine_id = $1 AND w.decision_request_id IS NOT NULL
              AND w.status IN ('succeeded', 'skipped')
              AND NOT EXISTS (SELECT 1 FROM routine_runs later
                              WHERE later.routine_id = w.routine_id AND later.id <> $2
                                AND later.started_at > w.started_at
                                AND later.status IN ('succeeded', 'skipped', 'paused')
                                AND COALESCE(later.run_spec->>'source', '') <> 'hook')
            ORDER BY w.started_at DESC LIMIT 1
            "#,
        )
        .bind(&claimed.routine_id)
        .bind(&claimed.run_id)
        .fetch_optional(self.pool())
        .await
        .map_err(|e| anyhow!("read routine {} decision answer: {e}", claimed.routine_id))
    }
}
