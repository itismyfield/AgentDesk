pub mod api_usage;

use serde::{Deserialize, Serialize};
use sqlx::{PgPool, QueryBuilder, Row};

pub(crate) use api_usage::build_rate_limit_pressure_payloads_pg;
pub use api_usage::{RateLimitsResponse, build_rate_limit_provider_payloads_pg, rate_limits_pg};

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Default, Serialize)]
pub struct AuditLogsResponse {
    pub logs: Vec<AuditLogView>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daily_counts: Option<Vec<AuditLogDailyCount>>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct AuditLogView {
    pub id: String,
    pub actor: String,
    pub action: String,
    pub entity_type: String,
    pub entity_id: String,
    pub summary: String,
    pub created_at: i64,
    pub card_title: Option<String>,
    pub card_issue_number: Option<i32>,
    pub card_issue_url: Option<String>,
    pub card_assigned_agent_id: Option<String>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision_trace: Option<routing_audit::RoutingDecisionTrace>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Deserialize, Serialize)]
pub struct AuditLogDailyCount {
    pub date: chrono::NaiveDate,
    pub count: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct AuditLogsParams<'a> {
    pub limit: i64,
    pub entity_type: Option<&'a str>,
    pub entity_id: Option<&'a str>,
    pub agent_id: Option<&'a str>,
    pub since: Option<chrono::DateTime<chrono::Utc>>,
    pub actor: Option<&'a str>,
}

pub async fn audit_logs_pg(
    pool: &PgPool,
    params: AuditLogsParams<'_>,
) -> Result<AuditLogsResponse, sqlx::Error> {
    let session_logs = params.entity_type == Some("session");
    let route_logs = params.entity_type == Some(routing_audit::ENTITY);
    let mut response = AuditLogsResponse::default();
    let limit = params.limit.max(0);
    let mut query = QueryBuilder::new("");
    if session_logs {
        query.push("WITH filtered AS (");
    }
    query.push("SELECT a.id, a.entity_type, a.entity_id, a.action, a.timestamp, a.actor, ");
    if route_logs {
        query.push("a.detail AS route_detail, ");
    }
    query.push(
        "c.title AS card_title,
                c.github_issue_number AS card_issue_number,
                c.github_issue_url AS card_issue_url,
                c.assigned_agent_id AS card_assigned_agent_id
         FROM audit_logs a
         LEFT JOIN kanban_cards c
           ON a.entity_type = 'kanban_card' AND a.entity_id = c.id
         WHERE 1=1",
    );
    if let Some(entity_type) = params.entity_type {
        query.push(" AND a.entity_type = ").push_bind(entity_type);
    } else {
        query
            .push(" AND (a.entity_type, a.action, a.actor) IS DISTINCT FROM (")
            .push_bind(routing_audit::ENTITY)
            .push(", ")
            .push_bind(routing_audit::ACTION)
            .push(", ")
            .push_bind(routing_audit::ACTOR)
            .push(")");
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
        let counts: sqlx::types::Json<Vec<AuditLogDailyCount>> = rows[0].try_get("daily_counts")?;
        response.daily_counts = Some(counts.0);
        if rows[0].try_get::<Option<i64>, _>("id")?.is_none() {
            rows.clear();
        }
    }
    response.logs = rows
        .iter()
        .map(|row| {
            let text = |column| row.try_get::<Option<String>, _>(column).ok().flatten();
            let entity_type = text("entity_type").unwrap_or_else(|| "system".to_string());
            let entity_id = text("entity_id").unwrap_or_default();
            let action = text("action").unwrap_or_else(|| "updated".to_string());
            let actor = text("actor").unwrap_or_default();
            let card_title = text("card_title");
            let card_issue_number = row
                .try_get::<Option<i32>, _>("card_issue_number")
                .ok()
                .flatten();
            let summary = build_audit_summary(
                &entity_type,
                &entity_id,
                &action,
                card_title.as_deref(),
                card_issue_number,
            );
            let created_at = row
                .try_get::<chrono::DateTime<chrono::Utc>, _>("timestamp")
                .map(|ts| ts.timestamp_millis())
                .unwrap_or(0);
            let routed =
                route_logs && actor == routing_audit::ACTOR && action == routing_audit::ACTION;
            let decision_trace = routed
                .then(|| row.try_get("route_detail").ok())
                .flatten()
                .and_then(routing_audit::decision_trace);
            AuditLogView {
                id: row.try_get::<i64, _>("id").unwrap_or(0).to_string(),
                actor,
                action,
                entity_type,
                entity_id,
                summary,
                created_at,
                card_title,
                card_issue_number,
                card_issue_url: text("card_issue_url"),
                card_assigned_agent_id: text("card_assigned_agent_id"),
                decision_trace,
            }
        })
        .collect();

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

pub mod routing_audit {
    use serde::{Deserialize, Serialize};
    use serde_json::Value;
    use sqlx::PgPool;

    pub const ENTITY: &str = "task_dispatch";
    pub const ACTION: &str = "capability_route_selected";
    pub const ACTOR: &str = "system:dispatch-routing-v1";

    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct Evidence {
        pub agent_id: Option<String>,
        pub target_instance_id: String,
        pub matched_rule_ids: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub eligible_candidates: Option<usize>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub preferred_labels: Vec<String>,
        pub requirements_checked: bool,
    }

    #[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
    #[derive(Debug, Clone, Serialize)]
    pub struct RoutingDecisionTrace {
        pub policy_name: &'static str,
        pub hit_policy: &'static str,
        pub matched_rule_ids: Vec<String>,
        pub inputs: RoutingDecisionInputs,
    }

    #[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
    #[derive(Debug, Clone, Serialize)]
    pub struct RoutingDecisionInputs {
        pub target_instance_id: String,
        pub requirements_checked: bool,
        #[cfg_attr(feature = "dashboard-ts", ts(optional))]
        #[serde(skip_serializing_if = "Option::is_none")]
        pub eligible_candidates: Option<usize>,
        #[cfg_attr(feature = "dashboard-ts", ts(as = "Option<Vec<String>>", optional))]
        #[serde(skip_serializing_if = "Vec::is_empty")]
        pub preferred_labels: Vec<String>,
    }

    pub(crate) async fn record_one(pool: &PgPool, entity_id: &str, evidence: Evidence) {
        if let Err(error) = sqlx::query(
            "INSERT INTO audit_logs (entity_type, entity_id, action, actor, detail)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(ENTITY)
        .bind(entity_id)
        .bind(ACTION)
        .bind(ACTOR)
        .bind(sqlx::types::Json(evidence))
        .execute(pool)
        .await
        {
            tracing::warn!(%error, "could not audit intake route");
        }
    }

    pub fn decision_trace(detail: Value) -> Option<RoutingDecisionTrace> {
        let evidence = serde_json::from_value::<Evidence>(detail).ok()?;
        if evidence.target_instance_id.trim().is_empty()
            || evidence.matched_rule_ids.is_empty()
            || evidence
                .matched_rule_ids
                .iter()
                .any(|rule| rule.trim().is_empty())
        {
            return None;
        }

        Some(RoutingDecisionTrace {
            policy_name: "intake_routing",
            hit_policy: "first_match",
            matched_rule_ids: evidence.matched_rule_ids,
            inputs: RoutingDecisionInputs {
                target_instance_id: evidence.target_instance_id,
                requirements_checked: evidence.requirements_checked,
                eligible_candidates: evidence.eligible_candidates,
                preferred_labels: evidence.preferred_labels,
            },
        })
    }
}
