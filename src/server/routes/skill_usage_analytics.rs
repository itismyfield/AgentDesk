use std::collections::HashMap;

use sqlx::PgPool;

use crate::error::{AppError, AppResult};

#[derive(Default)]
pub(super) struct UsageAggregate {
    pub calls: i64,
    pub last_used_at: Option<i64>,
}

impl UsageAggregate {
    fn add(&mut self, calls: i64, last_used_at: Option<i64>) {
        self.calls += calls;
        self.last_used_at = self.last_used_at.max(last_used_at);
    }
}

#[derive(Default)]
pub(super) struct SkillUsageSummary {
    pub overall: HashMap<String, UsageAggregate>,
    pub by_agent: HashMap<(String, String, String), UsageAggregate>,
}

pub(super) async fn collect_skill_usage_summary_pg(
    pool: &PgPool,
    days: Option<i64>,
    by_agent: bool,
) -> AppResult<SkillUsageSummary> {
    let rows = sqlx::query_as::<_, (String, Option<String>, Option<String>, i64, Option<i64>)>(
        "SELECT su.skill_id, CASE WHEN $2 THEN su.agent_id END,
                COALESCE(a.name_ko, a.name), COUNT(*),
                EXTRACT(EPOCH FROM MAX(su.used_at))::BIGINT * 1000
         FROM skill_usage su
         LEFT JOIN agents a ON $2 AND a.id = su.agent_id
         WHERE su.skill_id IS NOT NULL
           AND ($1::BIGINT IS NULL OR su.used_at >= NOW() - ($1::BIGINT * INTERVAL '1 day'))
         GROUP BY 1, 2, 3",
    )
    .bind(days)
    .bind(by_agent)
    .fetch_all(pool)
    .await
    .map_err(|error| AppError::database(format!("usage query failed: {error}")))?;

    let mut summary = SkillUsageSummary::default();
    for (raw, agent, name, calls, last) in rows {
        let id = raw.trim().trim_start_matches('/');
        if id.is_empty() {
            continue;
        }
        summary
            .overall
            .entry(id.to_owned())
            .or_default()
            .add(calls, last);
        if let Some(agent) = agent {
            let name = name.unwrap_or_else(|| agent.clone());
            summary
                .by_agent
                .entry((id.to_owned(), agent, name))
                .or_default()
                .add(calls, last);
        }
    }
    Ok(summary)
}
