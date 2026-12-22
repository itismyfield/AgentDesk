use axum::{Json, extract::State};
use serde::Serialize;
use sqlx::{PgPool, Row};
use std::collections::HashSet;

use super::AppState;
use super::respond::require_config_pool;
use crate::db::session_status::is_active_status;
use crate::error::{AppError, AppResult};
use crate::services::session_activity::SessionActivityResolver;

struct AgentStatsRow {
    id: String,
    status: Option<String>,
}

async fn load_agent_stats_pg(pool: &PgPool) -> Result<Vec<AgentStatsRow>, String> {
    let sql = "
        SELECT a.id,
               a.status
          FROM agents a
         ORDER BY a.id";

    let rows = sqlx::query(sql)
        .fetch_all(pool)
        .await
        .map_err(|error| format!("query postgres stats agents: {error}"))?;

    Ok(rows
        .into_iter()
        .map(|row| AgentStatsRow {
            id: row.try_get::<String, _>("id").unwrap_or_default(),
            status: row.try_get::<Option<String>, _>("status").ok().flatten(),
        })
        .collect())
}

async fn load_working_session_rows_pg(
    pool: &PgPool,
) -> Result<
    Vec<(
        Option<String>,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    )>,
    String,
> {
    let sql = "
        SELECT session_key,
               agent_id,
               status,
               active_dispatch_id,
               TO_CHAR(last_heartbeat AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS') AS last_heartbeat
          FROM sessions
         WHERE agent_id IS NOT NULL
           AND COALESCE(LOWER(BTRIM(status)), '') NOT IN ('aborted', 'disconnected')";

    let rows = sqlx::query(sql)
        .fetch_all(pool)
        .await
        .map_err(|error| format!("query postgres stats sessions: {error}"))?;

    Ok(rows
        .into_iter()
        .map(|row| {
            (
                row.try_get::<Option<String>, _>("session_key")
                    .ok()
                    .flatten(),
                row.try_get::<String, _>("agent_id").unwrap_or_default(),
                row.try_get::<Option<String>, _>("status").ok().flatten(),
                row.try_get::<Option<String>, _>("active_dispatch_id")
                    .ok()
                    .flatten(),
                row.try_get::<Option<String>, _>("last_heartbeat")
                    .ok()
                    .flatten(),
            )
        })
        .collect())
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct DashboardStats {
    agents: AgentStatusCounts,
    dispatched_count: i64,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
struct AgentStatusCounts {
    total: i64,
    working: i64,
    idle: i64,
    #[serde(rename = "break")]
    on_break: i64,
    offline: i64,
}

async fn get_stats_pg(pool: &PgPool) -> Result<DashboardStats, String> {
    let (agent_rows, session_rows) = tokio::try_join!(
        load_agent_stats_pg(pool),
        load_working_session_rows_pg(pool),
    )?;

    let mut resolver = SessionActivityResolver::new();
    let mut working_session_agents: HashSet<String> = HashSet::new();
    let mut dispatched_count = 0i64;
    for (session_key, agent_id, status, active_dispatch_id, last_heartbeat) in session_rows {
        let effective = resolver.resolve_db_only(
            session_key.as_deref(),
            status.as_deref(),
            active_dispatch_id.as_deref(),
            last_heartbeat.as_deref(),
        );
        if effective.is_working {
            working_session_agents.insert(agent_id);
            dispatched_count += 1;
        }
    }

    let total = agent_rows.len() as i64;
    let mut working = 0i64;
    let mut on_break = 0i64;
    let mut offline = 0i64;
    let mut idle = 0i64;
    for agent in &agent_rows {
        let effective_working = working_session_agents.contains(&agent.id)
            || agent.status.as_deref().is_some_and(is_active_status);
        if effective_working {
            working += 1;
            continue;
        }
        match agent.status.as_deref() {
            Some("break") => on_break += 1,
            Some("offline") => offline += 1,
            _ => idle += 1,
        }
    }

    Ok(DashboardStats {
        agents: AgentStatusCounts {
            total,
            working,
            idle,
            on_break,
            offline,
        },
        dispatched_count,
    })
}

/// GET /api/stats
pub async fn get_stats(State(state): State<AppState>) -> AppResult<Json<DashboardStats>> {
    let pool = require_config_pool(state.pg_pool_ref())?;
    let body = get_stats_pg(pool).await.map_err(AppError::database)?;
    Ok(Json(body))
}

#[cfg(test)]
pub(super) mod memento_feedback_stats_pg_tests {
    use super::{get_stats_pg, load_working_session_rows_pg};
    use crate::db::dispatch_test_db::DispatchPostgresTestDb;
    use crate::logging::test_capture::pin_callsite_interest;
    use std::{
        future::Future,
        sync::{
            Arc,
            atomic::{AtomicU64, Ordering},
        },
    };
    use tracing::{Event, Subscriber, instrument::WithSubscriber as _};
    use tracing_subscriber::{
        Layer,
        filter::filter_fn,
        layer::{Context, SubscriberExt as _},
    };

    const PG_TEST_PREFIX: &str = "agentdesk_pg_stats";

    pub(in crate::server::routes) async fn count_statements<T>(
        future: impl Future<Output = T>,
    ) -> (T, u64) {
        #[derive(Clone, Default)]
        struct StatementCount(Arc<AtomicU64>);

        impl<S: Subscriber> Layer<S> for StatementCount {
            fn on_event(&self, _: &Event<'_>, _: Context<'_, S>) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        let count = StatementCount::default();
        let sql_events = count
            .clone()
            .with_filter(filter_fn(|meta| meta.target() == "sqlx::query"));
        pin_callsite_interest();
        let result = future
            .with_subscriber(tracing_subscriber::registry().with(sql_events))
            .await;
        (result, count.0.load(Ordering::Relaxed))
    }

    #[tokio::test(flavor = "current_thread")]
    async fn get_stats_filters_terminal_sessions_and_preserves_db_only_contract_pg() {
        let pg_db = DispatchPostgresTestDb::create(PG_TEST_PREFIX, "stats working sessions").await;
        let pool = pg_db.connect_and_migrate().await;
        sqlx::raw_sql(
            "INSERT INTO agents (id, name, status) VALUES
                 ('a', 'Fresh', 'idle'), ('b', 'Stale', 'idle');
             INSERT INTO sessions (session_key, agent_id, status, active_dispatch_id, last_heartbeat)
             VALUES
                 ('fresh', 'a', 'turn_active', NULL, NOW()),
                 ('stale', 'b', 'turn_active', NULL, NOW() - INTERVAL '1 hour'),
                 ('nullable', 'a', NULL, 'dispatch-1', NOW()),
                 ('unassigned', NULL, 'turn_active', NULL, NOW()),
                 ('aborted', 'b', 'aborted', NULL, NOW()),
                 ('disconnected', 'b', 'disconnected', NULL, NOW());
             ALTER TABLE sessions DROP CONSTRAINT sessions_status_known_check;
             INSERT INTO sessions (session_key, agent_id, status, last_heartbeat) VALUES
                 ('legacy-aborted', 'b', ' ABORTED ', NOW()),
                 ('legacy-disconnected', 'b', ' DISCONNECTED ', NOW())",
        )
        .execute(&pool)
        .await
        .expect("seed working and legacy terminal sessions in isolated database");

        let rows = load_working_session_rows_pg(&pool)
            .await
            .expect("load working session candidates");
        let mut keys: Vec<_> = rows.iter().map(|row| row.0.as_deref()).collect();
        keys.sort_unstable();
        assert_eq!(keys, [Some("fresh"), Some("nullable"), Some("stale")]);

        let (stats, statements) = count_statements(get_stats_pg(&pool)).await;
        assert_eq!(statements, 2);
        assert_eq!(
            serde_json::to_value(stats.expect("get stats")).unwrap(),
            serde_json::json!({
                "agents": {
                    "total": 2,
                    "working": 1,
                    "idle": 1,
                    "break": 0,
                    "offline": 0
                },
                "dispatched_count": 2
            })
        );

        pool.close().await;
        pg_db.drop().await;
    }
}
