use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::json;
use sqlx::{PgPool, Row};
use std::collections::{HashMap, HashSet};

use super::AppState;
use super::session_activity::SessionActivityResolver;
use crate::db::session_status::is_active_status;
use crate::error::{AppError, AppResult, ErrorCode};

#[derive(Debug, Deserialize)]
pub struct MementoStatsQuery {
    pub hours: Option<usize>,
}

struct AgentStatsRow {
    id: String,
    department_id: Option<String>,
    status: Option<String>,
}

async fn load_agent_stats_pg(pool: &PgPool) -> Result<Vec<AgentStatsRow>, String> {
    let sql = "
        SELECT a.id,
               a.department,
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
            department_id: row
                .try_get::<Option<String>, _>("department")
                .ok()
                .flatten(),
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
           AND status != 'disconnected'";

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

async fn load_departments_pg(
    pool: &PgPool,
    agent_rows: &[AgentStatsRow],
    working_session_agents: &HashSet<String>,
) -> Result<Vec<serde_json::Value>, String> {
    let mut stats_by_dept: HashMap<String, (i64, i64)> = HashMap::new();
    for agent in agent_rows {
        let Some(dept_id) = agent.department_id.as_ref() else {
            continue;
        };
        let entry = stats_by_dept.entry(dept_id.clone()).or_insert((0, 0));
        entry.0 += 1;
        let effective_working = working_session_agents.contains(&agent.id)
            || agent.status.as_deref().is_some_and(is_active_status);
        if effective_working {
            entry.1 += 1;
        }
    }

    let sql = "
        SELECT id, name, name_ko, icon, color
          FROM departments
         ORDER BY sort_order, id";

    let rows = sqlx::query(sql)
        .fetch_all(pool)
        .await
        .map_err(|error| format!("query postgres stats departments: {error}"))?;

    Ok(rows
        .into_iter()
        .map(|row| {
            let dept_id = row.try_get::<String, _>("id").unwrap_or_default();
            let stats = stats_by_dept.get(&dept_id).copied().unwrap_or((0, 0));
            json!({
                "id": dept_id,
                "name": row.try_get::<Option<String>, _>("name").ok().flatten(),
                "name_ko": row.try_get::<Option<String>, _>("name_ko").ok().flatten(),
                "icon": row.try_get::<Option<String>, _>("icon").ok().flatten(),
                "color": row.try_get::<Option<String>, _>("color").ok().flatten(),
                "total_agents": stats.0,
                "working_agents": stats.1,
            })
        })
        .collect())
}

async fn load_kanban_stats_pg(pool: &PgPool) -> Result<(serde_json::Value, i64), String> {
    let kanban = load_kanban_cards_pg(pool).await?;
    let github_closed_today = load_github_closed_today_pg(pool).await?;
    Ok((kanban, github_closed_today))
}

async fn load_kanban_cards_pg(pool: &PgPool) -> Result<serde_json::Value, String> {
    let open_total: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::BIGINT
           FROM kanban_cards
          WHERE status NOT IN ('done', 'cancelled')",
    )
    .fetch_one(pool)
    .await
    .map_err(|error| format!("query postgres open_total: {error}"))?;

    let review_queue: i64 =
        sqlx::query_scalar("SELECT COUNT(*)::BIGINT FROM kanban_cards WHERE status = 'review'")
            .fetch_one(pool)
            .await
            .map_err(|error| format!("query postgres review_queue: {error}"))?;

    // Closed cards keep their last blocked_reason, so only open cards count as waiting on a person.
    let blocked_rows = sqlx::query(
        "SELECT review_status, blocked_reason
           FROM kanban_cards
          WHERE status NOT IN ('done', 'cancelled')",
    )
    .fetch_all(pool)
    .await
    .map_err(|error| format!("query postgres blocked cards: {error}"))?;
    let blocked = blocked_rows
        .into_iter()
        .filter(|row| {
            crate::manual_intervention::requires_manual_intervention(
                row.try_get::<Option<String>, _>("review_status")
                    .ok()
                    .flatten()
                    .as_deref(),
                row.try_get::<Option<String>, _>("blocked_reason")
                    .ok()
                    .flatten()
                    .as_deref(),
            )
        })
        .count() as i64;

    let failed: i64 =
        sqlx::query_scalar("SELECT COUNT(*)::BIGINT FROM kanban_cards WHERE status = 'failed'")
            .fetch_one(pool)
            .await
            .map_err(|error| format!("query postgres failed cards: {error}"))?;

    let waiting_acceptance: i64 =
        sqlx::query_scalar("SELECT COUNT(*)::BIGINT FROM kanban_cards WHERE status = 'requested'")
            .fetch_one(pool)
            .await
            .map_err(|error| format!("query postgres waiting_acceptance: {error}"))?;

    let stale_in_progress: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::BIGINT
           FROM kanban_cards kc
           LEFT JOIN task_dispatches td ON td.id = kc.latest_dispatch_id
          WHERE kc.status = 'in_progress'
            AND GREATEST(
                COALESCE(td.created_at, '-infinity'::timestamptz),
                COALESCE(kc.updated_at, '-infinity'::timestamptz),
                COALESCE(kc.started_at, '-infinity'::timestamptz)
            ) < NOW() - INTERVAL '100 minutes'",
    )
    .fetch_one(pool)
    .await
    .map_err(|error| format!("query postgres stale_in_progress: {error}"))?;

    let status_rows = sqlx::query(
        "SELECT status, COUNT(*)::BIGINT AS count
           FROM kanban_cards
          GROUP BY status",
    )
    .fetch_all(pool)
    .await
    .map_err(|error| format!("query postgres by_status: {error}"))?;
    let mut status_counts: HashMap<String, i64> = HashMap::new();
    for row in status_rows {
        if let Some(status) = row.try_get::<Option<String>, _>("status").ok().flatten() {
            status_counts.insert(
                status,
                row.try_get::<Option<i64>, _>("count")
                    .ok()
                    .flatten()
                    .unwrap_or(0),
            );
        }
    }

    let mut by_status = serde_json::Map::new();
    let statuses = [
        "backlog",
        "ready",
        "requested",
        "in_progress",
        "review",
        "failed",
        "done",
        "cancelled",
    ];
    for status in &statuses {
        by_status.insert(
            status.to_string(),
            json!(status_counts.get(*status).copied().unwrap_or(0)),
        );
    }

    let top_repo_rows = sqlx::query(
        "SELECT repo_id, COUNT(*)::BIGINT AS cnt
           FROM kanban_cards
          WHERE repo_id IS NOT NULL
            AND status NOT IN ('done', 'cancelled')
          GROUP BY repo_id
          ORDER BY cnt DESC, repo_id ASC
          LIMIT 5",
    )
    .fetch_all(pool)
    .await
    .map_err(|error| format!("query postgres top_repos: {error}"))?;
    let top_repos = top_repo_rows
        .into_iter()
        .map(|row| {
            let open_count = row.try_get::<Option<i64>, _>("cnt").ok().flatten().unwrap_or(0);
            json!({
                "github_repo": row.try_get::<Option<String>, _>("repo_id").ok().flatten().unwrap_or_default(),
                "open_count": open_count,
                "pressure_count": open_count,
            })
        })
        .collect::<Vec<_>>();

    Ok(json!({
        "open_total": open_total,
        "review_queue": review_queue,
        "blocked": blocked,
        "failed": failed,
        "waiting_acceptance": waiting_acceptance,
        "stale_in_progress": stale_in_progress,
        "by_status": by_status,
        "top_repos": top_repos,
    }))
}

async fn load_github_closed_today_pg(pool: &PgPool) -> Result<i64, String> {
    sqlx::query_scalar(
        "SELECT COUNT(*)::BIGINT
           FROM kanban_cards
          WHERE status = 'done'
            AND updated_at::date = CURRENT_DATE
            AND github_issue_url IS NOT NULL",
    )
    .fetch_one(pool)
    .await
    .map_err(|error| format!("query postgres github_closed_today: {error}"))
}

async fn get_stats_pg(pool: &PgPool) -> Result<serde_json::Value, String> {
    let agent_rows = load_agent_stats_pg(pool).await?;
    let session_rows = load_working_session_rows_pg(pool).await?;

    let mut resolver = SessionActivityResolver::new();
    let mut working_session_agents: HashSet<String> = HashSet::new();
    let mut dispatched_count = 0i64;
    for (session_key, agent_id, status, active_dispatch_id, last_heartbeat) in session_rows {
        let effective = resolver.resolve(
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

    let departments = load_departments_pg(pool, &agent_rows, &working_session_agents).await?;
    let (kanban, github_closed_today) = load_kanban_stats_pg(pool).await?;

    Ok(json!({
        "agents": {
            "total": total,
            "working": working,
            "idle": idle,
            "break": on_break,
            "offline": offline,
        },
        "departments": departments,
        "dispatched_count": dispatched_count,
        "kanban": kanban,
        "github_closed_today": github_closed_today,
    }))
}

/// GET /api/stats
pub async fn get_stats(
    State(state): State<AppState>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = state.pg_pool_ref().ok_or_else(|| {
        AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Config,
            "postgres pool unavailable",
        )
    })?;
    let body = get_stats_pg(pool)
        .await
        .map_err(|error| AppError::internal(error).with_code(ErrorCode::Database))?;
    Ok((StatusCode::OK, Json(body)))
}

/// GET /api/stats/memento
pub async fn get_memento_stats(
    State(state): State<AppState>,
    Query(params): Query<MementoStatsQuery>,
) -> (StatusCode, Json<serde_json::Value>) {
    let hours = params.hours.unwrap_or(24).clamp(1, 24 * 7);
    let mut snapshot = crate::services::memory::memento_call_metrics_snapshot(hours);
    append_memento_feedback_stats(&mut snapshot, &state).await;
    (StatusCode::OK, Json(snapshot))
}

async fn append_memento_feedback_stats(snapshot: &mut serde_json::Value, state: &AppState) {
    let Some((automatic, voluntary)) = load_memento_feedback_counts(state).await else {
        return;
    };

    if let Some(observability) = snapshot
        .get_mut("searchObservability")
        .and_then(serde_json::Value::as_object_mut)
    {
        observability.insert(
            "persisted_feedback_counts_by_trigger_type".to_string(),
            json!({
                "automatic": automatic,
                "voluntary": voluntary,
            }),
        );
    }
}

async fn load_memento_feedback_counts(state: &AppState) -> Option<(i64, i64)> {
    if let Some(pool) = state.pg_pool_ref() {
        let row = sqlx::query(
            "SELECT
                COALESCE(SUM(auto_tool_feedback_count), 0)::BIGINT AS automatic,
                COALESCE(SUM(manual_tool_feedback_count), 0)::BIGINT AS voluntary
             FROM memento_feedback_turn_stats",
        )
        .fetch_one(pool)
        .await
        .ok()?;
        return Some((
            row.try_get::<i64, _>("automatic").ok()?,
            row.try_get::<i64, _>("voluntary").ok()?,
        ));
    }

    load_memento_feedback_counts_legacy(state)
}

fn load_memento_feedback_counts_legacy(_state: &AppState) -> Option<(i64, i64)> {
    None
}

#[cfg(test)]
mod memento_feedback_stats_pg_tests {
    use super::{AppState, load_memento_feedback_counts};
    use crate::db::session_transcripts::{
        MementoFeedbackTurnStat, record_memento_feedback_turn_stats,
    };
    use crate::dispatch::test_support::DispatchPostgresTestDb;
    use crate::logging::test_capture::pin_callsite_interest;
    use serde_json::json;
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
    const PG_TEST_LABEL: &str = "stats memento feedback counts pg test";

    async fn count_statements<T>(future: impl Future<Output = T>) -> (T, u64) {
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

    fn test_state_with_pg(pg_pool: sqlx::PgPool) -> AppState {
        let mut config = crate::config::Config::default();
        config.policies.dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("policies");
        config.policies.hot_reload = false;
        let engine = crate::engine::PolicyEngine::new_with_pg(
            &config,
            Some(pg_pool.clone()),
            crate::services::discord::health::slot_row_host_refusal,
        )
        .unwrap();
        let tx = crate::eventbus::new_broadcast();
        let buf = crate::eventbus::spawn_batch_flusher(tx.clone());
        AppState {
            pg_pool: Some(pg_pool),
            engine,
            config: std::sync::Arc::new(crate::config::Config::default()),
            broadcast_tx: tx,
            batch_buffer: buf,
            health_registry: None,
            cluster_instance_id: None,
        }
    }

    fn stat(turn_id: &str, manual: i64, manual_covered: i64, auto: i64) -> MementoFeedbackTurnStat {
        MementoFeedbackTurnStat {
            turn_id: turn_id.to_string(),
            stat_date: "2026-07-08".to_string(),
            agent_id: "project-agentdesk".to_string(),
            provider: "codex".to_string(),
            recall_count: 6,
            manual_tool_feedback_count: manual,
            manual_covered_recall_count: manual_covered,
            auto_tool_feedback_count: auto,
            covered_recall_count: manual_covered,
        }
    }

    // #4307 PR-A: prove the restored writer round-trips through the /api/stats
    // reader (`load_memento_feedback_counts`): the reader returns the real
    // persisted SUM(auto_tool_feedback_count) / SUM(manual_tool_feedback_count),
    // and the writer's ON CONFLICT(turn_id) upsert replaces a turn in place.
    #[tokio::test]
    async fn load_memento_feedback_counts_returns_persisted_writer_values_pg() {
        let pg_db = DispatchPostgresTestDb::create(PG_TEST_PREFIX, PG_TEST_LABEL).await;
        let pool = pg_db.connect_and_migrate().await;
        let state = test_state_with_pg(pool.clone());

        // Empty table: the reader returns real zero sums (COALESCE), not None.
        assert_eq!(load_memento_feedback_counts(&state).await, Some((0, 0)));

        // Production-shaped row (auto is always 0 post-#4307) ...
        record_memento_feedback_turn_stats(Some(&pool), &stat("turn-1", 1, 1, 0))
            .await
            .expect("write turn-1");
        // ... plus a row with a non-zero auto count so the reader's `automatic`
        // sum column is exercised end-to-end, not just defaulted to 0.
        record_memento_feedback_turn_stats(Some(&pool), &stat("turn-2", 2, 2, 3))
            .await
            .expect("write turn-2");

        // automatic = 0 + 3, voluntary = 1 + 2.
        assert_eq!(load_memento_feedback_counts(&state).await, Some((3, 3)));

        // ON CONFLICT(turn_id) DO UPDATE replaces turn-2 in place (no dup row).
        record_memento_feedback_turn_stats(Some(&pool), &stat("turn-2", 5, 4, 1))
            .await
            .expect("upsert turn-2");

        // automatic = 0 + 1, voluntary = 1 + 5.
        assert_eq!(load_memento_feedback_counts(&state).await, Some((1, 6)));

        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test]
    async fn stats_kanban_counts_use_one_statement_pg() {
        let pg_db = DispatchPostgresTestDb::create(PG_TEST_PREFIX, "stats kanban pg test").await;
        let pool = pg_db.connect_and_migrate().await;
        sqlx::query(
            "INSERT INTO kanban_cards (
                 id, title, repo_id, status, review_status, blocked_reason, github_issue_url
             )
             SELECT id, id, repo_id, status, review_status, blocked_reason, github_issue_url
               FROM (VALUES
                   ('old-update',     'repo-b', 'in_progress', NULL, 'needs:human', NULL),
                   ('recent-update',  'repo-b', 'in_progress', NULL, 'ci:waiting:checks', NULL),
                   ('no-timestamps',  'repo-a', 'in_progress', NULL, 'needs:human', NULL),
                   ('recent-dispatch','repo-a', 'in_progress', NULL, NULL, NULL),
                   ('recent-start',   NULL,     'in_progress', NULL, '   ', NULL),
                   ('open-review',    'repo-c', 'review', 'dilemma_pending', 'ci:waiting', NULL),
                   ('open-failed',    'repo-d', 'failed', NULL, NULL, NULL),
                   ('open-requested', 'repo-e', 'requested', NULL, NULL, NULL),
                   ('open-ready',     'repo-f', 'ready', NULL, NULL, NULL),
                   ('legacy-state',   'repo-b', 'legacy_state', NULL, NULL, NULL),
                   ('done-today',     'repo-f', 'done', NULL, 'needs:human', 'https://github.com/o/r/issues/1'),
                   ('done-yesterday', 'repo-f', 'done', NULL, NULL, 'https://github.com/o/r/issues/2'),
                   ('done-unlinked',  NULL,     'done', NULL, NULL, NULL),
                   ('cancelled',      'repo-f', 'cancelled', 'dilemma_pending', 'needs:human',
                    'https://github.com/o/r/issues/3')
               ) AS cards(id, repo_id, status, review_status, blocked_reason, github_issue_url)",
        )
        .execute(&pool)
        .await
        .expect("insert stats cards");
        sqlx::query(
            "INSERT INTO task_dispatches (id, kanban_card_id)
             VALUES ('dispatch', 'recent-dispatch')",
        )
        .execute(&pool)
        .await
        .expect("insert recent dispatch");
        sqlx::query(
            "UPDATE kanban_cards
                SET updated_at = CASE id
                        WHEN 'no-timestamps' THEN NULL
                        WHEN 'old-update' THEN NOW() - INTERVAL '101 minutes'
                        WHEN 'recent-update' THEN NOW() - INTERVAL '99 minutes'
                        WHEN 'recent-dispatch' THEN NOW() - INTERVAL '101 minutes'
                        WHEN 'recent-start' THEN NOW() - INTERVAL '101 minutes'
                        WHEN 'done-yesterday' THEN CURRENT_DATE - INTERVAL '1 second'
                        ELSE CURRENT_DATE
                    END,
                    started_at = CASE WHEN id = 'recent-start' THEN NOW() - INTERVAL '99 minutes' END,
                    latest_dispatch_id = CASE WHEN id = 'recent-dispatch' THEN 'dispatch' END",
        )
        .execute(&pool)
        .await
        .expect("set stats timestamps");

        let (aggregate, aggregate_statements) =
            count_statements(super::load_kanban_stats_pg(&pool)).await;
        let (stats, total_statements) = count_statements(super::get_stats_pg(&pool)).await;

        pool.close().await;
        pg_db.drop().await;

        aggregate.expect("kanban aggregate");
        let stats = stats.expect("stats");
        assert_eq!(stats["github_closed_today"], 1);
        assert_eq!(
            stats["kanban"],
            json!({
                "open_total": 10,
                "review_queue": 1,
                "blocked": 3,
                "failed": 1,
                "waiting_acceptance": 1,
                "stale_in_progress": 2,
                "by_status": {
                    "backlog": 0, "ready": 1, "requested": 1, "in_progress": 5,
                    "review": 1, "failed": 1, "done": 3, "cancelled": 1,
                },
                "top_repos": [
                    {"github_repo": "repo-b", "open_count": 3, "pressure_count": 3},
                    {"github_repo": "repo-a", "open_count": 2, "pressure_count": 2},
                    {"github_repo": "repo-c", "open_count": 1, "pressure_count": 1},
                    {"github_repo": "repo-d", "open_count": 1, "pressure_count": 1},
                    {"github_repo": "repo-e", "open_count": 1, "pressure_count": 1},
                ],
            }),
        );
        assert_eq!(
            (aggregate_statements, total_statements),
            (1, 4),
            "(aggregate, total) SQL executions for /api/stats",
        );
    }
}
