use anyhow::Result;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::postgres::{PgArguments, PgRow};
use sqlx::query::Query;
use sqlx::{Postgres, Row};

use super::{
    RoutineStore, bounded_observation_push, precomputed_observation_from_kv, truncate_chars,
};

// Observation warnings share the routine store's tracing target.
const LOG_TARGET: &str = concat!(env!("CARGO_CRATE_NAME"), "::services::routines::store");

pub(super) const API_FRICTION_OBSERVATION_QUERY: &str = r#"
            SELECT fingerprint,
                   endpoint,
                   friction_type,
                   title,
                   event_count::BIGINT AS occurrences,
                   COALESCE(last_event_at, updated_at, created_at) AS last_seen_at
            FROM api_friction_issues
            WHERE COALESCE(last_event_at, updated_at, created_at) > NOW() - INTERVAL '30 days'
              AND event_count >= 2
            ORDER BY COALESCE(last_event_at, updated_at, created_at) DESC
            LIMIT 15
            "#;

fn optional_text(row: &PgRow, column: &str) -> Option<String> {
    row.try_get(column).ok().flatten()
}

fn text(row: &PgRow, column: &str) -> String {
    optional_text(row, column).unwrap_or_default()
}

fn occurrences(row: &PgRow) -> i64 {
    row.try_get("occurrences").unwrap_or(1)
}

fn observation(
    row: &PgRow,
    (source, category): (&str, &str),
    signature: String,
    summary: &str,
    weight: u8,
    evidence_ref: String,
) -> Value {
    let last_seen_at: DateTime<Utc> = row.try_get("last_seen_at").unwrap_or_else(|_| Utc::now());
    json!({
        "timestamp": last_seen_at.to_rfc3339(),
        "source": source,
        "category": category,
        "signature": signature,
        "summary": truncate_chars(summary, 240),
        "weight": weight,
        "occurrences": occurrences(row).clamp(1, 50),
        "evidence_ref": evidence_ref,
    })
}

impl RoutineStore {
    /// Fetch recent routine and system signals formatted as bounded observation items.
    ///
    /// Used to populate `ctx.observations` in `RoutineTickContext` so JS routines
    /// can accumulate evidence of recurring patterns without raw log or DB scanning.
    /// Precomputed digest rows must be stored under `routine_observation:*` keys
    /// in `kv_meta`; this keeps memento-derived inputs bounded to topic/count/examples
    /// snapshots instead of raw memory bodies.
    /// Results are truncated to `max_items` and `max_payload_bytes` before return.
    pub async fn fetch_recent_run_observations(
        &self,
        current_script_ref: Option<&str>,
        max_items: usize,
        max_payload_bytes: usize,
    ) -> Result<Vec<Value>> {
        let mut observations = Vec::new();
        if max_items == 0 || max_payload_bytes == 0 {
            return Ok(observations);
        }
        let mut sources = [
            self.fetch_kv_meta_observations().await,
            self.fetch_api_friction_observations().await,
            self.fetch_outbox_observations().await,
            self.fetch_routine_run_observations(current_script_ref)
                .await,
            self.fetch_session_pattern_observations().await,
            self.fetch_audit_log_observations().await,
        ]
        .map(Vec::into_iter);
        let mut total_bytes = 0;
        loop {
            let merged = observations.len();
            for observation in sources.iter_mut().filter_map(Iterator::next) {
                if !bounded_observation_push(
                    &mut observations,
                    &mut total_bytes,
                    max_items,
                    max_payload_bytes,
                    observation,
                ) {
                    return Ok(observations);
                }
            }
            if observations.len() == merged {
                return Ok(observations);
            }
        }
    }

    async fn observe(
        &self,
        source: &str,
        query: Query<'_, Postgres, PgArguments>,
        observation: impl Fn(&PgRow) -> Option<Value>,
    ) -> Vec<Value> {
        match query.fetch_all(&*self.pool).await {
            Ok(rows) => rows.iter().filter_map(observation).collect(),
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, source, %error, "skipping routine observation source");
                Vec::new()
            }
        }
    }

    /// Source 1: kv_meta precomputed digests.
    async fn fetch_kv_meta_observations(&self) -> Vec<Value> {
        let now = Utc::now();
        let query = sqlx::query(
            r#"
            SELECT key, value
            FROM kv_meta
            WHERE key LIKE 'routine_observation:%'
              AND (expires_at IS NULL OR expires_at > NOW())
            ORDER BY COALESCE(
                       NULLIF(substring(value FROM '"timestamp"[[:space:]]*:[[:space:]]*"([^"]+)"'), ''),
                       NULLIF(substring(value FROM '"last_seen_at"[[:space:]]*:[[:space:]]*"([^"]+)"'), ''),
                       NULLIF(substring(value FROM '"approved_at"[[:space:]]*:[[:space:]]*"([^"]+)"'), ''),
                       NULLIF(substring(value FROM '"dispatched_at"[[:space:]]*:[[:space:]]*"([^"]+)"'), ''),
                       ''
                     ) DESC,
                     key ASC
            LIMIT 20
            "#,
        );
        self.observe("kv_meta", query, |row| {
            let value = optional_text(row, "value");
            precomputed_observation_from_kv(&text(row, "key"), value.as_deref(), now)
        })
        .await
    }

    /// Source 2: api_friction_issues.
    async fn fetch_api_friction_observations(&self) -> Vec<Value> {
        let query = sqlx::query(API_FRICTION_OBSERVATION_QUERY);
        self.observe("api_friction_issues", query, |row| {
            let fingerprint = text(row, "fingerprint");
            Some(observation(
                row,
                ("api_friction", "api-friction"),
                format!("api-friction:{fingerprint}"),
                &format!(
                    "{} {}: {} ({} reports)",
                    text(row, "endpoint"),
                    text(row, "friction_type"),
                    text(row, "title").trim(),
                    occurrences(row)
                ),
                2,
                format!("api_friction_issues:{fingerprint}"),
            ))
        })
        .await
    }

    /// Source 3: message_outbox grouped failures.
    async fn fetch_outbox_observations(&self) -> Vec<Value> {
        let query = sqlx::query(
            r#"
            SELECT COALESCE(NULLIF(source, ''), 'message_outbox') AS source,
                   COALESCE(NULLIF(reason_code, ''), status) AS reason_code,
                   status,
                   COUNT(*)::BIGINT AS occurrences,
                   MAX(created_at) AS last_seen_at,
                   (ARRAY_AGG(error ORDER BY created_at DESC) FILTER (WHERE error IS NOT NULL))[1] AS last_error
            FROM message_outbox
            WHERE created_at > NOW() - INTERVAL '24 hours'
              AND (status IN ('failed', 'error') OR error IS NOT NULL)
            GROUP BY source, reason_code, status
            ORDER BY MAX(created_at) DESC
            LIMIT 10
            "#,
        );
        self.observe("message_outbox", query, |row| {
            let [source, reason_code, status] =
                ["source", "reason_code", "status"].map(|column| text(row, column));
            let mut summary = format!("{source} outbox {status} for {reason_code}");
            if let Some(error) = optional_text(row, "last_error").filter(|e| !e.is_empty()) {
                summary = format!("{summary}: {}", truncate_chars(&error, 120));
            }
            let key = format!("{source}:{reason_code}:{status}");
            Some(observation(
                row,
                ("message_outbox", "outbox-delivery"),
                format!("outbox-delivery:{key}"),
                &summary,
                2,
                format!("message_outbox:{key}"),
            ))
        })
        .await
    }

    /// Source 4: routine_runs grouped by (script_ref, action, status).
    ///
    /// Grouped so that repeated failures from the same routine emit one observation with
    /// a stable evidence_ref instead of one raw row per UUID run.  The raw UUID approach
    /// caused evidence_count to inflate ~N/tick and saturated score=100 after one tick.
    async fn fetch_routine_run_observations(&self, current_script_ref: Option<&str>) -> Vec<Value> {
        let query = sqlx::query(
            r#"
            WITH grouped_runs AS (
                SELECT r.script_ref,
                       (ARRAY_AGG(r.name ORDER BY rr.started_at DESC, rr.id DESC))[1] AS name,
                       COALESCE(rr.action, 'run') AS action,
                       rr.status,
                       COUNT(*)::BIGINT AS occurrences,
                       MAX(rr.started_at) AS last_seen_at,
                       (ARRAY_AGG(rr.error ORDER BY rr.started_at DESC, rr.id DESC)
                           FILTER (WHERE rr.error IS NOT NULL))[1] AS last_error
                FROM routine_runs rr
                JOIN routines r ON r.id = rr.routine_id
                WHERE rr.status IN ('succeeded', 'failed', 'skipped', 'error')
                  AND rr.started_at > NOW() - INTERVAL '24 hours'
                  AND ($1::text IS NULL OR r.script_ref <> $1)
                GROUP BY r.script_ref, COALESCE(rr.action, 'run'), rr.status
                ORDER BY MAX(rr.started_at) DESC
                LIMIT 25
            )
            SELECT grouped_runs.*,
                   sample.sample_ids
            FROM grouped_runs
            LEFT JOIN LATERAL (
                SELECT ARRAY(
                    SELECT rr_sample.id::text
                    FROM routine_runs rr_sample
                    JOIN routines r_sample ON r_sample.id = rr_sample.routine_id
                    WHERE r_sample.script_ref = grouped_runs.script_ref
                      AND COALESCE(rr_sample.action, 'run') = grouped_runs.action
                      AND rr_sample.status = grouped_runs.status
                      AND rr_sample.started_at > NOW() - INTERVAL '24 hours'
                      AND ($1::text IS NULL OR r_sample.script_ref <> $1)
                    ORDER BY rr_sample.started_at DESC
                    LIMIT 3
                ) AS sample_ids
            ) sample ON TRUE
            ORDER BY grouped_runs.last_seen_at DESC
            "#,
        )
        .bind(current_script_ref);
        self.observe("routine_runs", query, |row| {
            let [script_ref, name, action, status] =
                ["script_ref", "name", "action", "status"].map(|column| text(row, column));
            let mut summary = format!("{name} {action} {status}×{}", occurrences(row));
            if let Some(error) = optional_text(row, "last_error") {
                summary = format!("{summary}: {}", truncate_chars(&error, 120));
            }
            let key = format!("{script_ref}:{action}:{status}");
            let failed = matches!(status.as_str(), "failed" | "error");
            let mut observed = observation(
                row,
                ("routine_result", "routine-candidate"),
                key.clone(),
                &summary,
                if failed { 2 } else { 1 },
                format!("routine_runs:{key}"),
            );
            let samples: Vec<String> = row.try_get("sample_ids").unwrap_or_default();
            observed["sample_evidence_refs"] = samples
                .iter()
                .map(|id| format!("routine_run:{id}"))
                .collect();
            Some(observed)
        })
        .await
    }

    async fn fetch_session_pattern_observations(&self) -> Vec<Value> {
        let query = sqlx::query(
            r#"
            SELECT * FROM (
                SELECT agent_id,
                       COUNT(*) FILTER (WHERE user_message ILIKE ANY (ARRAY[
                           '%error%', '%fail%', '%오류%', '%실패%', '%에러%', '%안됨%', '%안 됨%'
                       ]))::BIGINT AS occurrences,
                       COUNT(*)::BIGINT AS total_turns,
                       MAX(created_at) AS last_seen_at
                FROM session_transcripts
                WHERE created_at > NOW() - INTERVAL '24 hours'
                GROUP BY agent_id
            ) sessions
            WHERE occurrences >= 3
            ORDER BY occurrences DESC
            LIMIT 10
            "#,
        );
        self.observe("session_transcripts", query, |row| {
            let agent_id = text(row, "agent_id");
            let total_turns: i64 = row.try_get("total_turns").unwrap_or(0);
            Some(observation(
                row,
                ("session_pattern", "session-pattern"),
                format!("session-pattern:{agent_id}"),
                &format!(
                    "session error pattern: agent={agent_id} error_mentions={}/{total_turns} turns",
                    occurrences(row)
                ),
                2,
                format!("session_transcripts:{agent_id}"),
            ))
        })
        .await
    }

    async fn fetch_audit_log_observations(&self) -> Vec<Value> {
        let query = sqlx::query(
            r#"
            SELECT COALESCE(NULLIF(entity_type, ''), 'unknown') AS entity_type,
                   COALESCE(NULLIF(action, ''), 'updated') AS action,
                   COALESCE(NULLIF(actor, ''), 'system') AS actor,
                   COUNT(*)::BIGINT AS occurrences,
                   MAX(timestamp) AS last_seen_at
            FROM audit_logs
            WHERE timestamp > NOW() - INTERVAL '24 hours'
            GROUP BY 1, 2, 3
            HAVING COUNT(*) >= 3
            ORDER BY occurrences DESC, last_seen_at DESC
            LIMIT 10
            "#,
        );
        self.observe("audit_logs", query, |row| {
            let [entity_type, action, actor] =
                ["entity_type", "action", "actor"].map(|column| text(row, column));
            let count = occurrences(row);
            let key = format!("audit_logs:{entity_type}:{action}:{actor}");
            Some(observation(
                row,
                ("audit_log", "log-signal"),
                format!("log-signal:{key}"),
                &format!("audit_logs repeated {entity_type}:{action} by {actor} ×{count}"),
                if count >= 5 { 2 } else { 1 },
                format!("audit_logs:{key}"),
            ))
        })
        .await
    }
}
