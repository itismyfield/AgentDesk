use anyhow::Result;
use chrono::{DateTime, Utc};
use sqlx::Row;

use crate::domain::automation_contract::PIPELINE_STAGE_ID;
use crate::services::automation_candidate_contract::has_complete_loop_contract;

use super::{
    RoutineStore, bounded_observation_push, include_automation_candidate_card_observations,
    precomputed_observation_from_kv, truncate_chars,
};

// Keep the tracing target used before the observation queries moved here.
const LOG_TARGET: &str = concat!(env!("CARGO_CRATE_NAME"), "::services::routines::store");

pub(super) const API_FRICTION_OBSERVATION_QUERY: &str = r#"
            SELECT fingerprint,
                   endpoint,
                   friction_type,
                   title,
                   event_count,
                   COALESCE(last_event_at, updated_at, created_at) AS last_seen_at
            FROM api_friction_issues
            WHERE COALESCE(last_event_at, updated_at, created_at) > NOW() - INTERVAL '30 days'
              AND event_count >= 2
            ORDER BY COALESCE(last_event_at, updated_at, created_at) DESC
            LIMIT $1
            "#;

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
    ) -> Result<Vec<serde_json::Value>> {
        if max_items == 0 || max_payload_bytes == 0 {
            return Ok(Vec::new());
        }

        // Per-source hard caps for fair merge so no single source monopolises the
        // ctx.observations slot budget (total 100 items / 64 KB).
        const CAP_KV_META: i64 = 20;
        const CAP_API_FRICTION: i64 = 15;
        const CAP_OUTBOX: i64 = 10;
        const CAP_ROUTINE_RUNS: i64 = 25;
        const CAP_KANBAN: i64 = 10;
        const CAP_DISPATCHES: i64 = 10;
        const CAP_SESSION: i64 = 10;
        const CAP_AUDIT_LOGS: i64 = 10;

        let now = Utc::now();

        // Each source is fetched by a dedicated helper that owns its query, error
        // fallback (warn + empty Vec), and row->observation mapping. Behavior is
        // identical to the previous inline form; this only splits responsibilities.
        let kv_obs = self.fetch_kv_meta_observations(CAP_KV_META, now).await;
        let friction_obs = self.fetch_api_friction_observations(CAP_API_FRICTION).await;
        let outbox_obs = self.fetch_outbox_observations(CAP_OUTBOX).await;
        let run_obs = self
            .fetch_routine_run_observations(current_script_ref, CAP_ROUTINE_RUNS)
            .await;
        let kanban_obs = self.fetch_kanban_stale_observations(CAP_KANBAN).await;
        let dispatch_obs = self.fetch_dispatch_retry_observations(CAP_DISPATCHES).await;
        let session_obs = self.fetch_session_pattern_observations(CAP_SESSION).await;
        let audit_obs = self.fetch_audit_log_observations(CAP_AUDIT_LOGS).await;
        let kanban_ready_obs = self.fetch_kanban_ready_observations().await;
        let kanban_dispatched_obs = self.fetch_kanban_dispatched_observations().await;

        // --- Fair merge: round-robin across all sources so no single source starves others ---
        use std::collections::VecDeque;
        let mut sources: Vec<VecDeque<serde_json::Value>> = vec![
            kv_obs.into(),
            friction_obs.into(),
            outbox_obs.into(),
            run_obs.into(),
            kanban_obs.into(),
            dispatch_obs.into(),
            session_obs.into(),
            audit_obs.into(),
        ];
        if include_automation_candidate_card_observations(current_script_ref) {
            sources.push(kanban_ready_obs.into());
            sources.push(kanban_dispatched_obs.into());
        }
        let mut observations = Vec::with_capacity(max_items.min(100));
        let mut total_bytes: usize = 0;
        'merge: loop {
            let mut any = false;
            for src in &mut sources {
                if let Some(obs) = src.pop_front() {
                    any = true;
                    if !bounded_observation_push(
                        &mut observations,
                        &mut total_bytes,
                        max_items,
                        max_payload_bytes,
                        obs,
                    ) {
                        break 'merge;
                    }
                }
            }
            if !any {
                break;
            }
        }

        Ok(observations)
    }

    /// Source 1: kv_meta precomputed digests.
    async fn fetch_kv_meta_observations(
        &self,
        cap: i64,
        now: DateTime<Utc>,
    ) -> Vec<serde_json::Value> {
        let digest_rows = match sqlx::query(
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
            LIMIT $1
            "#,
        )
        .bind(cap)
        .fetch_all(&*self.pool)
        .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    error = %error,
                    "skipping precomputed routine observation source"
                );
                Vec::new()
            }
        };

        let mut kv_obs: Vec<serde_json::Value> = Vec::new();
        for row in &digest_rows {
            let key: String = row.try_get("key").unwrap_or_default();
            let value: Option<String> = row.try_get("value").ok().flatten();
            if let Some(obs) = precomputed_observation_from_kv(&key, value.as_deref(), now) {
                kv_obs.push(obs);
            }
        }
        kv_obs
    }

    /// Source 2: api_friction_issues.
    async fn fetch_api_friction_observations(&self, cap: i64) -> Vec<serde_json::Value> {
        let api_rows = match sqlx::query(API_FRICTION_OBSERVATION_QUERY)
            .bind(cap)
            .fetch_all(&*self.pool)
            .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, error = %error, "skipping api friction observation source");
                Vec::new()
            }
        };

        let mut friction_obs: Vec<serde_json::Value> = Vec::new();
        for row in &api_rows {
            let fingerprint: String = row.try_get("fingerprint").unwrap_or_default();
            let endpoint: String = row.try_get("endpoint").unwrap_or_default();
            let friction_type: String = row.try_get("friction_type").unwrap_or_default();
            let title: String = row.try_get("title").unwrap_or_default();
            let event_count: i32 = row.try_get("event_count").unwrap_or(1);
            let last_seen_at: DateTime<Utc> =
                row.try_get("last_seen_at").unwrap_or_else(|_| Utc::now());
            let summary = truncate_chars(
                &format!(
                    "{endpoint} {friction_type}: {} ({event_count} reports)",
                    title.trim()
                ),
                240,
            );
            friction_obs.push(serde_json::json!({
                "timestamp": last_seen_at.to_rfc3339(),
                "source": "api_friction",
                "category": "api-friction",
                "signature": format!("api-friction:{fingerprint}"),
                "summary": summary,
                "weight": 2,
                "occurrences": event_count.max(1).min(50),
                "evidence_ref": format!("api_friction_issues:{fingerprint}"),
            }));
        }
        friction_obs
    }

    /// Source 3: message_outbox grouped failures.
    async fn fetch_outbox_observations(&self, cap: i64) -> Vec<serde_json::Value> {
        let outbox_rows = match sqlx::query(
            r#"
            SELECT COALESCE(NULLIF(source, ''), 'message_outbox') AS source,
                   COALESCE(NULLIF(reason_code, ''), status) AS reason_code,
                   status,
                   COUNT(*)::BIGINT AS occurrence_count,
                   MAX(created_at) AS last_seen_at,
                   (ARRAY_AGG(error ORDER BY created_at DESC) FILTER (WHERE error IS NOT NULL))[1] AS last_error
            FROM message_outbox
            WHERE created_at > NOW() - INTERVAL '24 hours'
              AND (status IN ('failed', 'error') OR error IS NOT NULL)
            GROUP BY source, reason_code, status
            ORDER BY MAX(created_at) DESC
            LIMIT $1
            "#,
        )
        .bind(cap)
        .fetch_all(&*self.pool)
        .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, error = %error, "skipping outbox delivery observation source");
                Vec::new()
            }
        };

        let mut outbox_obs: Vec<serde_json::Value> = Vec::new();
        for row in &outbox_rows {
            let source: String = row
                .try_get("source")
                .unwrap_or_else(|_| "message_outbox".into());
            let reason_code: String = row.try_get("reason_code").unwrap_or_default();
            let status: String = row.try_get("status").unwrap_or_default();
            let occurrence_count: i64 = row.try_get("occurrence_count").unwrap_or(1);
            let last_seen_at: DateTime<Utc> =
                row.try_get("last_seen_at").unwrap_or_else(|_| Utc::now());
            let last_error: Option<String> = row.try_get("last_error").ok().flatten();
            let summary =
                if let Some(error) = last_error.as_deref().filter(|value| !value.is_empty()) {
                    format!(
                        "{source} outbox {status} for {reason_code}: {}",
                        truncate_chars(error, 120)
                    )
                } else {
                    format!("{source} outbox {status} for {reason_code}")
                };
            outbox_obs.push(serde_json::json!({
                "timestamp": last_seen_at.to_rfc3339(),
                "source": "message_outbox",
                "category": "outbox-delivery",
                "signature": format!("outbox-delivery:{source}:{reason_code}:{status}"),
                "summary": truncate_chars(&summary, 240),
                "weight": 2,
                "occurrences": occurrence_count.max(1).min(50),
                "evidence_ref": format!("message_outbox:{source}:{reason_code}:{status}"),
            }));
        }
        outbox_obs
    }

    /// Source 4: routine_runs grouped by (script_ref, action, status).
    ///
    /// Grouped so that repeated failures from the same routine emit one observation with
    /// a stable evidence_ref instead of one raw row per UUID run.  The raw UUID approach
    /// caused evidence_count to inflate ~N/tick and saturated score=100 after one tick.
    async fn fetch_routine_run_observations(
        &self,
        current_script_ref: Option<&str>,
        cap: i64,
    ) -> Vec<serde_json::Value> {
        let run_rows = match sqlx::query(
            r#"
            WITH grouped_runs AS (
                SELECT r.script_ref,
                       (ARRAY_AGG(r.name ORDER BY rr.started_at DESC, rr.id DESC))[1] AS name,
                       COALESCE(rr.action, 'run') AS action,
                       rr.status,
                       COUNT(*)::BIGINT AS occurrence_count,
                       MAX(rr.started_at) AS latest_at,
                       (ARRAY_AGG(rr.error ORDER BY rr.started_at DESC, rr.id DESC)
                           FILTER (WHERE rr.error IS NOT NULL))[1] AS last_error
                FROM routine_runs rr
                JOIN routines r ON r.id = rr.routine_id
                WHERE rr.status IN ('succeeded', 'failed', 'skipped', 'error')
                  AND rr.started_at > NOW() - INTERVAL '24 hours'
                  AND ($1::text IS NULL OR r.script_ref <> $1)
                GROUP BY r.script_ref, COALESCE(rr.action, 'run'), rr.status
                ORDER BY MAX(rr.started_at) DESC
                LIMIT $2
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
            ORDER BY grouped_runs.latest_at DESC
            "#,
        )
        .bind(current_script_ref)
        .bind(cap)
        .fetch_all(&*self.pool)
        .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, error = %error, "skipping routine run observation source");
                Vec::new()
            }
        };

        let mut run_obs: Vec<serde_json::Value> = Vec::new();
        for row in &run_rows {
            let script_ref: String = row.try_get("script_ref").unwrap_or_default();
            let name: String = row.try_get("name").unwrap_or_default();
            let action: String = row.try_get("action").unwrap_or_else(|_| "run".into());
            let status: String = row.try_get("status").unwrap_or_default();
            let occurrence_count: i64 = row.try_get("occurrence_count").unwrap_or(1);
            let latest_at: DateTime<Utc> = row.try_get("latest_at").unwrap_or_else(|_| Utc::now());
            let last_error: Option<String> = row.try_get("last_error").ok().flatten();
            let sample_ids: Vec<String> = row.try_get("sample_ids").unwrap_or_default();

            let weight: u8 = if status == "failed" || status == "error" {
                2
            } else {
                1
            };
            let summary = if let Some(ref err) = last_error {
                format!(
                    "{name} {action} {status}×{occurrence_count}: {}",
                    truncate_chars(err, 120)
                )
            } else {
                format!("{name} {action} {status}×{occurrence_count}")
            };
            let sample_refs: Vec<serde_json::Value> = sample_ids
                .iter()
                .take(3)
                .map(|id| serde_json::Value::String(format!("routine_run:{id}")))
                .collect();

            run_obs.push(serde_json::json!({
                "timestamp": latest_at.to_rfc3339(),
                "source": "routine_result",
                "category": "routine-candidate",
                "signature": format!("{script_ref}:{action}:{status}"),
                "summary": truncate_chars(&summary, 240),
                "weight": weight,
                "occurrences": (occurrence_count as u32).clamp(1, 50),
                // Stable across ticks: does not contain a per-run UUID.
                "evidence_ref": format!("routine_runs:{script_ref}:{action}:{status}"),
                "sample_evidence_refs": sample_refs,
            }));
        }
        run_obs
    }

    /// Source 5: kanban_cards stale or blocked.
    async fn fetch_kanban_stale_observations(&self, cap: i64) -> Vec<serde_json::Value> {
        let kanban_rows = match sqlx::query(
            r#"
            SELECT id,
                   COALESCE(NULLIF(TRIM(title), ''), id) AS title,
                   status,
                   COALESCE(assigned_agent_id, '') AS assigned_agent_id,
                   blocked_reason,
                   GREATEST(updated_at, created_at) AS last_seen_at,
                   EXTRACT(EPOCH FROM (NOW() - GREATEST(updated_at, created_at))) / 3600.0
                       AS stuck_hours
            FROM kanban_cards
            WHERE status NOT IN ('done', 'cancelled', 'archived', 'detached')
              AND (pipeline_stage_id IS NULL OR pipeline_stage_id != $1)
              AND GREATEST(updated_at, created_at) < NOW() - INTERVAL '24 hours'
              AND (
                    blocked_reason IS NOT NULL
                    OR GREATEST(updated_at, created_at) < NOW() - INTERVAL '48 hours'
                  )
            ORDER BY GREATEST(updated_at, created_at) ASC
            LIMIT $2
            "#,
        )
        .bind(PIPELINE_STAGE_ID)
        .bind(cap)
        .fetch_all(&*self.pool)
        .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, error = %error, "skipping kanban stale observation source");
                Vec::new()
            }
        };

        let mut kanban_obs: Vec<serde_json::Value> = Vec::new();
        for row in &kanban_rows {
            let card_id: String = row.try_get("id").unwrap_or_default();
            let title: String = row.try_get("title").unwrap_or_default();
            let status: String = row.try_get("status").unwrap_or_default();
            let assigned: String = row.try_get("assigned_agent_id").unwrap_or_default();
            let blocked_reason: Option<String> = row.try_get("blocked_reason").ok().flatten();
            let last_seen_at: DateTime<Utc> =
                row.try_get("last_seen_at").unwrap_or_else(|_| Utc::now());
            let stuck_hours: f64 = row.try_get("stuck_hours").unwrap_or(0.0);
            let stuck_days = (stuck_hours / 24.0).round() as u32;
            let summary = if let Some(ref reason) = blocked_reason {
                format!(
                    "kanban blocked: {} ({}d, agent={}) — {}",
                    truncate_chars(&title, 80),
                    stuck_days,
                    assigned,
                    truncate_chars(reason, 80)
                )
            } else {
                format!(
                    "kanban stale: {} ({}d stuck in {}, agent={})",
                    truncate_chars(&title, 80),
                    stuck_days,
                    status,
                    assigned
                )
            };
            let weight: u8 = if blocked_reason.is_some() { 2 } else { 1 };
            // Group by status so multiple stale cards accumulate under one candidate
            // (per-card signature would never reach evidence_count >= 5 gate)
            let sig_group = if blocked_reason.is_some() {
                "blocked"
            } else {
                &status
            };
            kanban_obs.push(serde_json::json!({
                "timestamp": last_seen_at.to_rfc3339(),
                "source": "kanban_stale",
                "category": "kanban-flow",
                "signature": format!("kanban-stale:{sig_group}"),
                "summary": truncate_chars(&summary, 240),
                "weight": weight,
                "occurrences": stuck_days.clamp(1, 50),
                "evidence_ref": format!("kanban_cards:{card_id}"),
            }));
        }
        kanban_obs
    }

    /// Source 6: task_dispatches high-retry.
    async fn fetch_dispatch_retry_observations(&self, cap: i64) -> Vec<serde_json::Value> {
        let dispatch_rows = match sqlx::query(
            r#"
            SELECT id,
                   COALESCE(NULLIF(TRIM(title), ''), id) AS title,
                   from_agent_id,
                   to_agent_id,
                   status,
                   retry_count,
                   GREATEST(updated_at, created_at) AS last_seen_at
            FROM task_dispatches
            WHERE retry_count >= 2
              AND status IN ('failed', 'error', 'pending', 'in_progress')
              AND GREATEST(updated_at, created_at) > NOW() - INTERVAL '24 hours'
            ORDER BY retry_count DESC, GREATEST(updated_at, created_at) DESC
            LIMIT $1
            "#,
        )
        .bind(cap)
        .fetch_all(&*self.pool)
        .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, error = %error, "skipping dispatch retry observation source");
                Vec::new()
            }
        };

        let mut dispatch_obs: Vec<serde_json::Value> = Vec::new();
        for row in &dispatch_rows {
            let dispatch_id: String = row.try_get("id").unwrap_or_default();
            let title: String = row.try_get("title").unwrap_or_default();
            let from_agent: String = row.try_get("from_agent_id").unwrap_or_default();
            let to_agent: String = row.try_get("to_agent_id").unwrap_or_default();
            let status: String = row.try_get("status").unwrap_or_default();
            let retry_count: i64 = row.try_get("retry_count").unwrap_or(0);
            let last_seen_at: DateTime<Utc> =
                row.try_get("last_seen_at").unwrap_or_else(|_| Utc::now());
            let summary = format!(
                "dispatch {status} ×{retry_count} retries: {} ({from_agent}→{to_agent})",
                truncate_chars(&title, 100)
            );
            dispatch_obs.push(serde_json::json!({
                "timestamp": last_seen_at.to_rfc3339(),
                "source": "dispatch_retry",
                "category": "dispatch-retry",
                "signature": format!("dispatch-retry:{from_agent}:{to_agent}:{status}"),
                "summary": truncate_chars(&summary, 240),
                "weight": 2,
                "occurrences": (retry_count as u64).clamp(1, 50),
                "evidence_ref": format!("task_dispatches:{dispatch_id}"),
            }));
        }
        dispatch_obs
    }

    /// Source 7: session_transcripts repeated error patterns per agent.
    async fn fetch_session_pattern_observations(&self, cap: i64) -> Vec<serde_json::Value> {
        let session_rows = match sqlx::query(
            r#"
            SELECT agent_id,
                   COUNT(*) FILTER (
                       WHERE user_message ILIKE '%error%'
                          OR user_message ILIKE '%fail%'
                          OR user_message ILIKE '%오류%'
                          OR user_message ILIKE '%실패%'
                          OR user_message ILIKE '%에러%'
                          OR user_message ILIKE '%안됨%'
                          OR user_message ILIKE '%안 됨%'
                   )::BIGINT AS error_mention_count,
                   COUNT(*)::BIGINT AS total_turns,
                   MAX(created_at) AS last_seen_at
            FROM session_transcripts
            WHERE created_at > NOW() - INTERVAL '24 hours'
            GROUP BY agent_id
            HAVING COUNT(*) FILTER (
                       WHERE user_message ILIKE '%error%'
                          OR user_message ILIKE '%fail%'
                          OR user_message ILIKE '%오류%'
                          OR user_message ILIKE '%실패%'
                          OR user_message ILIKE '%에러%'
                          OR user_message ILIKE '%안됨%'
                          OR user_message ILIKE '%안 됨%'
                   ) >= 3
            ORDER BY error_mention_count DESC
            LIMIT $1
            "#,
        )
        .bind(cap)
        .fetch_all(&*self.pool)
        .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, error = %error, "skipping session pattern observation source");
                Vec::new()
            }
        };

        let mut session_obs: Vec<serde_json::Value> = Vec::new();
        for row in &session_rows {
            let agent_id: String = row.try_get("agent_id").unwrap_or_default();
            let error_count: i64 = row.try_get("error_mention_count").unwrap_or(0);
            let total_turns: i64 = row.try_get("total_turns").unwrap_or(0);
            let last_seen_at: DateTime<Utc> =
                row.try_get("last_seen_at").unwrap_or_else(|_| Utc::now());
            let summary = format!(
                "session error pattern: agent={agent_id} error_mentions={error_count}/{total_turns} turns"
            );
            session_obs.push(serde_json::json!({
                "timestamp": last_seen_at.to_rfc3339(),
                "source": "session_pattern",
                "category": "session-pattern",
                "signature": format!("session-pattern:{agent_id}"),
                "summary": truncate_chars(&summary, 240),
                "weight": 2,
                "occurrences": (error_count as u32).clamp(1, 50),
                "evidence_ref": format!("session_transcripts:{agent_id}"),
            }));
        }
        session_obs
    }

    /// Source 8: audit/log signals grouped by action/source.
    async fn fetch_audit_log_observations(&self, cap: i64) -> Vec<serde_json::Value> {
        let audit_rows = match sqlx::query(
            r#"
            WITH grouped_logs AS (
                SELECT 'audit_logs' AS source_table,
                       COALESCE(NULLIF(entity_type, ''), 'unknown') AS entity_type,
                       COALESCE(NULLIF(action, ''), 'updated') AS action,
                       COALESCE(NULLIF(actor, ''), 'system') AS actor,
                       COUNT(*)::BIGINT AS occurrence_count,
                       MAX(timestamp) AS last_seen_at
                FROM audit_logs
                WHERE timestamp > NOW() - INTERVAL '24 hours'
                GROUP BY COALESCE(NULLIF(entity_type, ''), 'unknown'),
                         COALESCE(NULLIF(action, ''), 'updated'),
                         COALESCE(NULLIF(actor, ''), 'system')
                HAVING COUNT(*) >= 3

                UNION ALL

                SELECT 'kanban_audit_logs' AS source_table,
                       'kanban_card' AS entity_type,
                       CONCAT(
                           COALESCE(NULLIF(from_status, ''), 'unknown'),
                           '->',
                           COALESCE(NULLIF(to_status, ''), 'unknown')
                       ) AS action,
                       COALESCE(NULLIF(source, ''), 'system') AS actor,
                       COUNT(*)::BIGINT AS occurrence_count,
                       MAX(created_at) AS last_seen_at
                FROM kanban_audit_logs
                WHERE created_at > NOW() - INTERVAL '24 hours'
                GROUP BY CONCAT(
                             COALESCE(NULLIF(from_status, ''), 'unknown'),
                             '->',
                             COALESCE(NULLIF(to_status, ''), 'unknown')
                         ),
                         COALESCE(NULLIF(source, ''), 'system')
                HAVING COUNT(*) >= 3
            )
            SELECT source_table, entity_type, action, actor, occurrence_count, last_seen_at
            FROM grouped_logs
            ORDER BY occurrence_count DESC, last_seen_at DESC
            LIMIT $1
            "#,
        )
        .bind(cap)
        .fetch_all(&*self.pool)
        .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, error = %error, "skipping audit/log observation source");
                Vec::new()
            }
        };

        let mut audit_obs: Vec<serde_json::Value> = Vec::new();
        for row in &audit_rows {
            let source_table: String = row.try_get("source_table").unwrap_or_default();
            let entity_type: String = row.try_get("entity_type").unwrap_or_default();
            let action: String = row.try_get("action").unwrap_or_default();
            let actor: String = row.try_get("actor").unwrap_or_default();
            let occurrence_count: i64 = row.try_get("occurrence_count").unwrap_or(1);
            let last_seen_at: DateTime<Utc> =
                row.try_get("last_seen_at").unwrap_or_else(|_| Utc::now());
            let summary = format!(
                "{source_table} repeated {entity_type}:{action} by {actor} ×{occurrence_count}"
            );
            audit_obs.push(serde_json::json!({
                "timestamp": last_seen_at.to_rfc3339(),
                "source": "audit_log",
                "category": "log-signal",
                "signature": format!("log-signal:{source_table}:{entity_type}:{action}:{actor}"),
                "summary": truncate_chars(&summary, 240),
                "weight": if occurrence_count >= 5 { 2 } else { 1 },
                "occurrences": (occurrence_count as u32).clamp(1, 50),
                "evidence_ref": format!("audit_logs:{source_table}:{entity_type}:{action}:{actor}"),
            }));
        }
        audit_obs
    }

    /// Source 9: kanban_ready – automation-candidate cards awaiting execution.
    async fn fetch_kanban_ready_observations(&self) -> Vec<serde_json::Value> {
        let kanban_ready_rows = match sqlx::query(
            r#"
            SELECT id,
                   COALESCE(NULLIF(TRIM(title), ''), id) AS title,
                   COALESCE(assigned_agent_id, '') AS assigned_agent_id,
                   metadata,
                   created_at,
                   updated_at
            FROM kanban_cards
            WHERE status = 'ready'
              AND pipeline_stage_id = $1
              AND NULLIF(metadata->'program'->>'repo_dir', '') IS NOT NULL
              AND jsonb_typeof(metadata->'program'->'allowed_write_paths') = 'array'
              AND jsonb_array_length(metadata->'program'->'allowed_write_paths') > 0
              AND NULLIF(metadata->'program'->>'metric_name', '') IS NOT NULL
              AND metadata->'program' ? 'metric_target'
            ORDER BY updated_at ASC
            LIMIT 20
            "#,
        )
        .bind(PIPELINE_STAGE_ID)
        .fetch_all(&*self.pool)
        .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, error = %error, "skipping kanban_ready observation source");
                Vec::new()
            }
        };

        let mut kanban_ready_obs: Vec<serde_json::Value> = Vec::new();
        for row in &kanban_ready_rows {
            let card_id: String = row.try_get("id").unwrap_or_default();
            let title: String = row.try_get("title").unwrap_or_default();
            let assigned: String = row.try_get("assigned_agent_id").unwrap_or_default();
            let updated_at: DateTime<Utc> =
                row.try_get("updated_at").unwrap_or_else(|_| Utc::now());
            let metadata: serde_json::Value = row
                .try_get::<serde_json::Value, _>("metadata")
                .unwrap_or(serde_json::Value::Null);
            if !has_complete_loop_contract(&metadata) {
                continue;
            }
            kanban_ready_obs.push(serde_json::json!({
                "timestamp": updated_at.to_rfc3339(),
                "source": "kanban_ready",
                "category": "automation-candidate",
                "pipeline_stage_id": PIPELINE_STAGE_ID,
                "signature": format!("kanban-ready:{card_id}"),
                "summary": format!("automation candidate ready: {} (agent={})", truncate_chars(&title, 100), assigned),
                "weight": 3,
                "occurrences": 1,
                "evidence_ref": format!("kanban_cards:{card_id}"),
                "card_id": card_id,
                "metadata": metadata,
            }));
        }
        kanban_ready_obs
    }

    /// Source 10: kanban_dispatched – recently completed automation-candidate cards.
    async fn fetch_kanban_dispatched_observations(&self) -> Vec<serde_json::Value> {
        let kanban_dispatched_rows = match sqlx::query(
            r#"
            SELECT id,
                   COALESCE(NULLIF(TRIM(title), ''), id) AS title,
                   metadata,
                   updated_at
            FROM kanban_cards
            WHERE status = 'done'
              AND pipeline_stage_id = $1
              AND updated_at > NOW() - INTERVAL '7 days'
            ORDER BY updated_at DESC
            LIMIT 20
            "#,
        )
        .bind(PIPELINE_STAGE_ID)
        .fetch_all(&*self.pool)
        .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, error = %error, "skipping kanban_dispatched observation source");
                Vec::new()
            }
        };

        let mut kanban_dispatched_obs: Vec<serde_json::Value> = Vec::new();
        for row in &kanban_dispatched_rows {
            let card_id: String = row.try_get("id").unwrap_or_default();
            let title: String = row.try_get("title").unwrap_or_default();
            let updated_at: DateTime<Utc> =
                row.try_get("updated_at").unwrap_or_else(|_| Utc::now());
            let metadata: serde_json::Value = row
                .try_get::<serde_json::Value, _>("metadata")
                .unwrap_or(serde_json::Value::Null);
            if !has_complete_loop_contract(&metadata) {
                continue;
            }
            kanban_dispatched_obs.push(serde_json::json!({
                "timestamp": updated_at.to_rfc3339(),
                "source": "kanban_dispatched",
                "category": "automation-candidate",
                "pipeline_stage_id": PIPELINE_STAGE_ID,
                "signature": format!("kanban-dispatched:{card_id}"),
                "summary": format!("automation candidate dispatched: {}", truncate_chars(&title, 120)),
                "weight": 1,
                "occurrences": 1,
                "evidence_ref": format!("kanban_cards:{card_id}"),
                "card_id": card_id,
            }));
        }
        kanban_dispatched_obs
    }
}
