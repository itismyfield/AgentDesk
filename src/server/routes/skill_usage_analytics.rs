use sqlx::{PgPool, Row};

use crate::error::{AppError, AppResult};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SkillUsageSummary {
    pub skill_id: String,
    pub agent_id: Option<String>,
    pub agent_name: Option<String>,
    pub aggregate: UsageAggregate,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct UsageAggregate {
    pub calls: i64,
    pub last_used_at: Option<i64>,
}

fn normalize_skill_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('/');
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[derive(Clone, Copy)]
pub(super) enum UsageScope {
    Overall,
    Agent,
}

pub(super) async fn collect_skill_usage_summary_pg(
    pool: &PgPool,
    days: Option<i64>,
    scope: UsageScope,
) -> AppResult<Vec<SkillUsageSummary>> {
    let (agents, join, group, label) = match scope {
        UsageScope::Overall => (
            "NULL::TEXT AS agent_id, NULL::TEXT AS agent_name",
            "",
            "",
            "usage",
        ),
        UsageScope::Agent => (
            "su.agent_id, COALESCE(a.name_ko, a.name, su.agent_id) AS agent_name",
            "LEFT JOIN agents a ON a.id = su.agent_id",
            ", su.agent_id, COALESCE(a.name_ko, a.name, su.agent_id)",
            "agent usage",
        ),
    };
    let filter = match (scope, days) {
        (UsageScope::Overall, None) => "",
        (UsageScope::Overall, Some(_)) => {
            "WHERE su.used_at >= NOW() - ($1::BIGINT * INTERVAL '1 day')"
        }
        (UsageScope::Agent, None) => "WHERE su.agent_id IS NOT NULL",
        (UsageScope::Agent, Some(_)) => {
            "WHERE su.used_at >= NOW() - ($1::BIGINT * INTERVAL '1 day') AND su.agent_id IS NOT NULL"
        }
    };
    let sql = format!(
        "SELECT su.skill_id, {agents}, COUNT(*)::BIGINT AS calls,
         (EXTRACT(EPOCH FROM MAX(su.used_at))::BIGINT * 1000) AS last_used_at_ms
         FROM skill_usage su {join} {filter} GROUP BY su.skill_id{group}"
    );
    let query = sqlx::query(&sql);
    let query = match days {
        Some(days) => query.bind(days),
        None => query,
    };
    let rows = query
        .fetch_all(pool)
        .await
        .map_err(|error| AppError::database(format!("{label} query failed: {error}")))?;

    Ok(rows
        .into_iter()
        .filter_map(|row| {
            Some(SkillUsageSummary {
                skill_id: normalize_skill_id(&row.try_get::<String, _>("skill_id").ok()?)?,
                agent_id: row.try_get("agent_id").ok().flatten(),
                agent_name: row.try_get("agent_name").ok().flatten(),
                aggregate: UsageAggregate {
                    calls: row.try_get("calls").unwrap_or_default(),
                    last_used_at: row.try_get("last_used_at_ms").ok().flatten(),
                },
            })
        })
        .collect())
}
