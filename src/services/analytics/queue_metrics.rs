use super::dto::{AuditLogDailyCount, AuditLogsParams, AuditLogsResponse};
use crate::services::cluster::routing_audit::{self, trace_from_detail};
use serde_json::{Value, json};
use sqlx::{PgPool, QueryBuilder, Row};

pub async fn audit_logs_pg(
    pool: &PgPool,
    params: AuditLogsParams<'_>,
) -> Result<AuditLogsResponse, sqlx::Error> {
    let session_logs = params.entity_type == Some("session");
    let routing_logs = params.entity_type == Some(routing_audit::ENTITY);
    let mut response = AuditLogsResponse::default();
    let limit = params.limit.max(0);
    response.logs = if session_logs
        || routing_logs
        || sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (
                SELECT 1 FROM audit_logs
                WHERE (entity_type, action, actor) IS DISTINCT FROM ($1, $2, $3)
             )",
        )
        .bind(routing_audit::ENTITY)
        .bind(routing_audit::ACTION)
        .bind(routing_audit::ACTOR)
        .fetch_one(pool)
        .await?
    {
        let mut query = QueryBuilder::new("");
        if session_logs {
            query.push("WITH filtered AS (");
        }
        query.push(
            "SELECT a.id, a.entity_type, a.entity_id, a.action, a.timestamp, a.actor,
                    CASE WHEN a.entity_type = ",
        );
        query
            .push_bind(routing_audit::ENTITY)
            .push(" AND a.action = ")
            .push_bind(routing_audit::ACTION)
            .push(" AND a.actor = ")
            .push_bind(routing_audit::ACTOR)
            .push(
                " THEN a.detail ELSE NULL END AS routing_detail,
                    c.title AS card_title,
                    c.github_issue_number AS card_issue_number,
                    c.github_issue_url AS card_issue_url,
                    c.assigned_agent_id AS card_assigned_agent_id
             FROM audit_logs a
             LEFT JOIN kanban_cards c
               ON a.entity_type = 'kanban_card' AND a.entity_id = c.id
             WHERE 1=1",
            );
        if params.entity_type.is_none() {
            query
                .push(" AND (a.entity_type, a.action, a.actor) IS DISTINCT FROM (")
                .push_bind(routing_audit::ENTITY)
                .push(", ")
                .push_bind(routing_audit::ACTION)
                .push(", ")
                .push_bind(routing_audit::ACTOR)
                .push(")");
        }
        if let Some(entity_type) = params.entity_type {
            query.push(" AND a.entity_type = ").push_bind(entity_type);
        }
        if let Some(entity_id) = params.entity_id {
            query.push(" AND a.entity_id = ").push_bind(entity_id);
        }
        if let Some(agent_id) = params.agent_id {
            query
                .push(" AND a.entity_type = 'kanban_card' AND c.assigned_agent_id = ")
                .push_bind(agent_id);
        }
        if let Some(since) = params.since {
            query.push(" AND a.timestamp >= ").push_bind(since);
        }
        if let Some(actor) = params.actor {
            query.push(" AND a.actor = ").push_bind(actor);
        }
        if session_logs {
            // Keep the counts and limited page on the same database snapshot.
            query.push(
                ")
                 SELECT page.*, daily.daily_counts
                 FROM (
                     SELECT COALESCE(jsonb_agg(to_jsonb(day_count) ORDER BY day_count.date), '[]')
                         AS daily_counts
                     FROM (
                         SELECT (timestamp AT TIME ZONE 'Asia/Seoul')::date AS date,
                                COUNT(*) AS count
                         FROM filtered
                         WHERE timestamp IS NOT NULL
                         GROUP BY 1
                     ) day_count
                 ) daily
                 LEFT JOIN (
                     SELECT * FROM filtered ORDER BY timestamp DESC, id DESC LIMIT ",
            );
            query.push_bind(limit);
            query.push(") page ON true ORDER BY page.timestamp DESC, page.id DESC");
        } else {
            query
                .push(" ORDER BY a.timestamp DESC LIMIT ")
                .push_bind(limit);
        }

        let mut rows = query.build().fetch_all(pool).await?;
        if session_logs {
            // The LEFT JOIN provides a row even when the page is empty.
            let counts: sqlx::types::Json<Vec<AuditLogDailyCount>> =
                rows[0].try_get("daily_counts")?;
            response.daily_counts = Some(counts.0);
            if rows[0].try_get::<Option<i64>, _>("id")?.is_none() {
                rows.clear();
            }
        }
        rows.into_iter()
            .map(|row| {
                let entity_type = row
                    .try_get::<Option<String>, _>("entity_type")
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "system".to_string());
                let entity_id = row
                    .try_get::<Option<String>, _>("entity_id")
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                let action = row
                    .try_get::<Option<String>, _>("action")
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "updated".to_string());
                let created_at = row
                    .try_get::<chrono::DateTime<chrono::Utc>, _>("timestamp")
                    .map(|ts| ts.timestamp_millis())
                    .unwrap_or(0);
                let actor = row
                    .try_get::<Option<String>, _>("actor")
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                let card_title = row
                    .try_get::<Option<String>, _>("card_title")
                    .ok()
                    .flatten();
                let card_issue_number = row
                    .try_get::<Option<i32>, _>("card_issue_number")
                    .ok()
                    .flatten();
                let card_issue_url = row
                    .try_get::<Option<String>, _>("card_issue_url")
                    .ok()
                    .flatten();
                let card_assigned_agent_id = row
                    .try_get::<Option<String>, _>("card_assigned_agent_id")
                    .ok()
                    .flatten();
                let routing_detail: Option<Value> = row.try_get("routing_detail")?;
                let summary = build_audit_summary(
                    &entity_type,
                    &entity_id,
                    &action,
                    card_title.as_deref(),
                    card_issue_number,
                );
                Ok(json!({
                    "id": row.try_get::<i64, _>("id").unwrap_or(0).to_string(),
                    "actor": actor,
                    "action": action,
                    "entity_type": entity_type,
                    "entity_id": entity_id,
                    "summary": summary,
                    "decision_trace": routing_detail.and_then(trace_from_detail),
                    "created_at": created_at,
                    "card_title": card_title,
                    "card_issue_number": card_issue_number,
                    "card_issue_url": card_issue_url,
                    "card_assigned_agent_id": card_assigned_agent_id,
                }))
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()?
    } else {
        if let Some(entity_type) = params.entity_type {
            if entity_type != "kanban_card" {
                return Ok(response);
            }
        }

        let mut query = QueryBuilder::new(
            "SELECT k.id, k.card_id, k.from_status, k.to_status, k.source, k.created_at,
                    c.title AS card_title,
                    c.github_issue_number AS card_issue_number,
                    c.github_issue_url AS card_issue_url,
                    c.assigned_agent_id AS card_assigned_agent_id
             FROM kanban_audit_logs k
             LEFT JOIN kanban_cards c ON k.card_id = c.id
             WHERE 1=1",
        );
        if let Some(card_id) = params.entity_id {
            query.push(" AND k.card_id = ").push_bind(card_id);
        }
        if let Some(agent_id) = params.agent_id {
            query
                .push(" AND c.assigned_agent_id = ")
                .push_bind(agent_id);
        }
        if let Some(since) = params.since {
            query.push(" AND k.created_at >= ").push_bind(since);
        }
        if let Some(actor) = params.actor {
            query.push(" AND k.source = ").push_bind(actor);
        }
        query
            .push(" ORDER BY k.created_at DESC LIMIT ")
            .push_bind(limit);

        query
            .build()
            .fetch_all(pool)
            .await?
            .into_iter()
            .map(|row| {
                let card_id = row.try_get::<String, _>("card_id").unwrap_or_default();
                let from_status = row
                    .try_get::<Option<String>, _>("from_status")
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "unknown".to_string());
                let to_status = row
                    .try_get::<Option<String>, _>("to_status")
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "unknown".to_string());
                let actor = row
                    .try_get::<Option<String>, _>("source")
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "hook".to_string());
                let created_at = row
                    .try_get::<chrono::DateTime<chrono::Utc>, _>("created_at")
                    .map(|ts| ts.timestamp_millis())
                    .unwrap_or(0);
                let card_title = row
                    .try_get::<Option<String>, _>("card_title")
                    .ok()
                    .flatten();
                let card_issue_number = row
                    .try_get::<Option<i32>, _>("card_issue_number")
                    .ok()
                    .flatten();
                let card_issue_url = row
                    .try_get::<Option<String>, _>("card_issue_url")
                    .ok()
                    .flatten();
                let card_assigned_agent_id = row
                    .try_get::<Option<String>, _>("card_assigned_agent_id")
                    .ok()
                    .flatten();
                let action = format!("{from_status}->{to_status}");
                let summary = build_audit_summary(
                    "kanban_card",
                    &card_id,
                    &action,
                    card_title.as_deref(),
                    card_issue_number,
                );
                json!({
                    "id": format!("kanban-{}", row.try_get::<i64, _>("id").unwrap_or(0)),
                    "actor": actor.clone(),
                    "action": action,
                    "entity_type": "kanban_card",
                    "entity_id": card_id,
                    "summary": summary,
                    "decision_trace": null,
                    "metadata": {
                        "from_status": from_status,
                        "to_status": to_status,
                        "source": actor,
                    },
                    "created_at": created_at,
                    "card_title": card_title,
                    "card_issue_number": card_issue_number,
                    "card_issue_url": card_issue_url,
                    "card_assigned_agent_id": card_assigned_agent_id,
                })
            })
            .collect::<Vec<_>>()
    };

    Ok(response)
}

fn build_audit_summary(
    entity_type: &str,
    entity_id: &str,
    action: &str,
    card_title: Option<&str>,
    card_issue_number: Option<i32>,
) -> String {
    if entity_type == "kanban_card" {
        if let Some(title) = card_title {
            return match card_issue_number {
                Some(num) => format!("#{num} {title} · {action}"),
                None => format!("{title} · {action}"),
            };
        }
        if let Some(num) = card_issue_number {
            return format!("#{num} · {action}");
        }
    }
    if entity_id.is_empty() {
        format!("{entity_type} {action}")
    } else {
        format!("{entity_type}:{entity_id} {action}")
    }
}
