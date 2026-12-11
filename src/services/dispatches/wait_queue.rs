//! Wait-queue wake-up for dispatch outbox routing constraints.
//!
//! Wait rows remain `pending`, but carry `wait_reason`. Claim selection skips
//! those rows until this module re-evaluates routing constraints and clears the
//! wait fields for the selected owner.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use std::sync::{OnceLock, RwLock};

use crate::config::ClusterConfig;
use crate::db::dispatches::outbox::wait_reason_from_routing_diagnostics;
use crate::services::dispatches::routing_constraint::{RoutingDispatch, RoutingEngine};

use super::{cluster_default_required_capabilities, effective_required_capabilities};

const DEFAULT_WAKE_LIMIT: i64 = 20;
const WAKE_UP_HISTORY_LIMIT: usize = 50;
const SELECT_WAIT_ROWS_FOR_WAKE_SQL: &str = r#"
        SELECT
            o.id,
            o.dispatch_id,
            COALESCE(o.required_capabilities, td.required_capabilities) AS required_capabilities,
            o.wait_started_at,
            o.wake_up_history
         FROM dispatch_outbox o
         LEFT JOIN task_dispatches td ON td.id = o.dispatch_id
         WHERE o.status = 'pending'
           AND o.wait_reason IS NOT NULL
         ORDER BY o.created_at ASC, o.id ASC
         FOR UPDATE OF o SKIP LOCKED
         LIMIT $1
"#;

static RUNTIME_CLUSTER_CONFIG: OnceLock<RwLock<ClusterConfig>> = OnceLock::new();

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct DispatchOutboxWakeSummary {
    pub(crate) trigger: String,
    pub(crate) reassigned: u64,
    pub(crate) timed_out: u64,
    pub(crate) still_waiting: u64,
}

impl DispatchOutboxWakeSummary {
    pub(crate) fn is_empty(&self) -> bool {
        self.reassigned == 0 && self.timed_out == 0 && self.still_waiting == 0
    }
}

pub fn set_runtime_cluster_config(cluster_config: ClusterConfig) {
    let lock = RUNTIME_CLUSTER_CONFIG.get_or_init(|| RwLock::new(cluster_config.clone()));
    match lock.write() {
        Ok(mut guard) => *guard = cluster_config,
        Err(poisoned) => *poisoned.into_inner() = cluster_config,
    }
}

fn runtime_cluster_config_snapshot() -> ClusterConfig {
    let Some(lock) = RUNTIME_CLUSTER_CONFIG.get() else {
        return ClusterConfig::default();
    };
    match lock.read() {
        Ok(guard) => guard.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

pub(crate) fn spawn_cached_constraint_release_wake(
    pool: PgPool,
    trigger: &'static str,
    dispatch_id: String,
    source: &'static str,
) {
    #[cfg(any(test, feature = "test-support"))]
    test_support::record_cached_wake(&pool, trigger, &dispatch_id, source);
    spawn_wait_queue_wake_pg(
        pool,
        runtime_cluster_config_snapshot(),
        trigger,
        source,
        Some(dispatch_id),
    );
}

pub async fn wake_cached_constraint_release_pg(
    pool: &PgPool,
    trigger: &str,
) -> Result<DispatchOutboxWakeSummary, String> {
    wake_waiting_dispatch_outbox_pg(pool, &runtime_cluster_config_snapshot(), trigger).await
}

pub(crate) fn spawn_wait_queue_wake_pg(
    pool: PgPool,
    cluster_config: ClusterConfig,
    trigger: &'static str,
    source: &'static str,
    dispatch_id: Option<String>,
) {
    tokio::spawn(async move {
        match wake_waiting_dispatch_outbox_pg(&pool, &cluster_config, trigger).await {
            Ok(summary) if !summary.is_empty() => tracing::info!(
                trigger = summary.trigger,
                reassigned = summary.reassigned,
                timed_out = summary.timed_out,
                still_waiting = summary.still_waiting,
                dispatch_id = dispatch_id.as_deref(),
                source,
                "[dispatch] dispatch outbox wait queue wake-up"
            ),
            Ok(_) => {}
            Err(error) => tracing::warn!(
                error,
                dispatch_id = dispatch_id.as_deref(),
                source,
                "[dispatch] dispatch outbox wait queue wake-up failed"
            ),
        }
    });
}

pub(crate) async fn wake_waiting_dispatch_outbox_pg(
    pool: &PgPool,
    cluster_config: &ClusterConfig,
    trigger: &str,
) -> Result<DispatchOutboxWakeSummary, String> {
    let lease_ttl_secs = cluster_config.lease_ttl_secs.max(1);
    let mut worker_nodes =
        crate::services::cluster::node_registry::list_worker_nodes(pool, lease_ttl_secs).await?;
    let routing_engine = RoutingEngine::from_cluster_config(cluster_config);
    let cluster_default = cluster_default_required_capabilities(&cluster_config.dispatch_routing);
    let now = Utc::now();

    let mut tx = pool
        .begin()
        .await
        .map_err(|error| format!("begin dispatch outbox wake tx: {error}"))?;
    let rows = sqlx::query(SELECT_WAIT_ROWS_FOR_WAKE_SQL)
        .bind(DEFAULT_WAKE_LIMIT)
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| format!("select dispatch outbox wait rows: {error}"))?;

    let mut summary = DispatchOutboxWakeSummary {
        trigger: trigger.to_string(),
        ..DispatchOutboxWakeSummary::default()
    };
    for row in rows {
        let outbox_id: i64 = row.get("id");
        let dispatch_id: String = row.get("dispatch_id");
        let dispatch_required = row
            .try_get::<Option<Value>, _>("required_capabilities")
            .ok()
            .flatten();
        let wait_started_at = row
            .try_get::<Option<DateTime<Utc>>, _>("wait_started_at")
            .ok()
            .flatten();
        let existing_history = row
            .try_get::<Option<Value>, _>("wake_up_history")
            .ok()
            .flatten();
        let (effective_required, routing_origin) =
            effective_required_capabilities(dispatch_required.as_ref(), cluster_default.as_ref());
        let route_required = effective_required.clone().unwrap_or_else(|| json!({}));
        let dispatch = RoutingDispatch::new(dispatch_id.clone(), None, effective_required.clone());
        let routing_decision = routing_engine.route(&worker_nodes, &route_required, &dispatch);
        let diagnostics = wake_diagnostics(
            trigger,
            &dispatch_id,
            dispatch_required.as_ref(),
            effective_required.as_ref(),
            routing_origin,
            &routing_decision,
            now,
        );
        let wait_reason = wait_reason_from_routing_diagnostics(&diagnostics);
        let event = json!({
            "trigger": trigger,
            "checked_at": now,
            "selected": routing_decision.selected_instance_id(),
            "wait_reason": wait_reason,
        });
        let wake_up_history =
            append_bounded_wake_history(existing_history.as_ref(), event, WAKE_UP_HISTORY_LIMIT);

        if let Some(selected) = routing_decision.selected_instance_id() {
            sqlx::query(
                "UPDATE dispatch_outbox
                    SET claim_owner = $2,
                        wait_reason = NULL,
                        wait_started_at = NULL,
                        next_attempt_at = NULL,
                        routing_diagnostics = $3,
                        constraint_results = $4,
                        wake_up_history = $5
                  WHERE id = $1",
            )
            .bind(outbox_id)
            .bind(selected)
            .bind(&diagnostics)
            .bind(diagnostics.get("constraint_results"))
            .bind(&wake_up_history)
            .execute(&mut *tx)
            .await
            .map_err(|error| format!("reassign dispatch outbox wait row {outbox_id}: {error}"))?;
            super::increment_active_dispatch_count(&mut worker_nodes, selected);
            summary.reassigned += 1;
            continue;
        }

        if wait_timed_out(
            wait_started_at,
            cluster_config.dispatch_routing.wait_timeout_secs,
            now,
        ) {
            let reason = wait_reason
                .clone()
                .unwrap_or_else(|| "dispatch outbox wait timed out".to_string());
            sqlx::query(
                "UPDATE dispatch_outbox
                    SET status = 'failed',
                        error = $2,
                        routing_diagnostics = $3,
                        constraint_results = $4,
                        wake_up_history = $5
                  WHERE id = $1",
            )
            .bind(outbox_id)
            .bind(format!("wait timeout: {reason}"))
            .bind(&diagnostics)
            .bind(diagnostics.get("constraint_results"))
            .bind(&wake_up_history)
            .execute(&mut *tx)
            .await
            .map_err(|error| format!("timeout dispatch outbox wait row {outbox_id}: {error}"))?;
            summary.timed_out += 1;
            continue;
        }

        sqlx::query(
            "UPDATE dispatch_outbox
                SET claim_owner = NULL,
                    wait_reason = $2,
                    wait_started_at = COALESCE(wait_started_at, NOW()),
                    next_attempt_at = NULL,
                    routing_diagnostics = $3,
                    constraint_results = $4,
                    wake_up_history = $5
              WHERE id = $1",
        )
        .bind(outbox_id)
        .bind(wait_reason.as_deref())
        .bind(&diagnostics)
        .bind(diagnostics.get("constraint_results"))
        .bind(&wake_up_history)
        .execute(&mut *tx)
        .await
        .map_err(|error| format!("refresh dispatch outbox wait row {outbox_id}: {error}"))?;
        summary.still_waiting += 1;
    }

    tx.commit()
        .await
        .map_err(|error| format!("commit dispatch outbox wake tx: {error}"))?;
    Ok(summary)
}

fn wake_diagnostics(
    trigger: &str,
    dispatch_id: &str,
    dispatch_required_capabilities: Option<&Value>,
    effective_required_capabilities: Option<&Value>,
    routing_origin: &str,
    routing_decision: &crate::services::dispatches::routing_constraint::RoutingEngineDecision,
    checked_at: DateTime<Utc>,
) -> Value {
    json!({
        "dispatch_id": dispatch_id,
        "claim_owner": null,
        "decision": {
            "instance_id": null,
            "eligible": routing_decision.selected.is_some(),
            "reasons": Vec::<String>::new(),
        },
        "selected": &routing_decision.selected,
        "candidates": &routing_decision.candidates,
        "constraint_results": routing_decision.constraint_results_json(),
        "required_capabilities": dispatch_required_capabilities,
        "effective_required_capabilities": effective_required_capabilities,
        "routing_origin": routing_origin,
        "wake_up": {
            "trigger": trigger,
            "checked_at": checked_at,
        },
        "checked_at": checked_at,
    })
}

fn append_bounded_wake_history(
    existing_history: Option<&Value>,
    event: Value,
    limit: usize,
) -> Value {
    let mut entries = existing_history
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    entries.push(event);
    if entries.len() > limit {
        let drain_count = entries.len() - limit;
        entries.drain(0..drain_count);
    }
    Value::Array(entries)
}

fn wait_timed_out(
    wait_started_at: Option<DateTime<Utc>>,
    wait_timeout_secs: Option<u64>,
    now: DateTime<Utc>,
) -> bool {
    let Some(timeout_secs) = wait_timeout_secs else {
        return false;
    };
    let Some(wait_started_at) = wait_started_at else {
        return false;
    };
    now.signed_duration_since(wait_started_at).num_seconds() >= timeout_secs as i64
}

#[cfg(any(test, feature = "test-support"))]
mod test_support;
#[cfg(any(test, feature = "test-support"))]
pub use test_support::cached_wakes;

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::PgPool;

    struct TestPg {
        _lock: crate::db::postgres::PostgresTestLifecycleGuard,
        admin_url: String,
        database_name: String,
        pool: PgPool,
    }

    impl TestPg {
        async fn fresh(label: &str) -> Self {
            let lock = crate::db::postgres::lock_test_lifecycle();
            let base = crate::db::postgres::postgres_test_database_url_base()
                .expect("POSTGRES_TEST_DATABASE_URL_BASE required for wait queue PG tests"); // agentdesk-audit: allow-unwrap — test-only fixture: a missing or unreachable PostgreSQL fails the test instead of passing silently
            let admin_db = std::env::var("POSTGRES_TEST_ADMIN_DB")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| "postgres".to_string());
            let admin_url = format!("{base}/{admin_db}");
            let database_name = format!("agentdesk_wait_queue_{}", uuid::Uuid::new_v4().simple());
            let database_url = format!("{base}/{database_name}");
            crate::db::postgres::create_test_database(&admin_url, &database_name, label)
                .await
                .unwrap_or_else(|error| panic!("{label}: create test database: {error}")); // agentdesk-audit: allow-unwrap — test-only fixture: a missing or unreachable PostgreSQL fails the test instead of passing silently
            let pool = match crate::db::postgres::connect_test_pool_and_migrate(
                &database_url,
                label,
            )
            .await
            {
                Ok(pool) => pool,
                Err(error) => {
                    let _ =
                        crate::db::postgres::drop_test_database(&admin_url, &database_name, label)
                            .await;
                    panic!("{label}: connect + migrate: {error}"); // agentdesk-audit: allow-unwrap — test-only fixture: a missing or unreachable PostgreSQL fails the test instead of passing silently
                }
            };
            Self {
                _lock: lock,
                admin_url,
                database_name,
                pool,
            }
        }

        async fn cleanup(self, label: &str) {
            self.pool.close().await;
            let _ = crate::db::postgres::drop_test_database(
                &self.admin_url,
                &self.database_name,
                label,
            )
            .await;
        }
    }

    #[test]
    fn dispatch_routing_input_preserves_capabilities_and_origin() {
        use crate::services::dispatches::{
            cluster_default_required_capabilities, effective_required_capabilities,
        };

        let routing = crate::config::ClusterDispatchRoutingConfig {
            default_preferred_labels: vec!["linux".to_string(), "wsl".to_string()],
            ..Default::default()
        };
        let cluster_default = cluster_default_required_capabilities(&routing);
        let no_default = cluster_default_required_capabilities(&Default::default());
        let fallback = Some(json!({"preferred": {"labels": ["linux", "wsl"]}}));
        let explicit = Some(json!({"providers": ["codex"]}));
        let array = Some(json!([]));
        let scalar = Some(json!(false));
        for (required, default, expected, origin) in [
            (&explicit, &cluster_default, &explicit, "dispatch"),
            (&array, &cluster_default, &array, "dispatch"),
            (&scalar, &cluster_default, &scalar, "dispatch"),
            (
                &Some(Value::Null),
                &cluster_default,
                &fallback,
                "cluster_default",
            ),
            (
                &Some(json!({})),
                &cluster_default,
                &fallback,
                "cluster_default",
            ),
            (&None, &cluster_default, &fallback, "cluster_default"),
            (&None, &no_default, &None, "none"),
        ] {
            let (selected, source) =
                effective_required_capabilities(required.as_ref(), default.as_ref());
            assert_eq!(
                (selected.as_ref(), source),
                (expected.as_ref(), origin),
                "{required:?}"
            );
        }
    }

    #[test]
    fn dispatch_active_count_has_one_implementation() {
        let count =
            |id: &str, value: Value| json!({"instance_id": id, "active_dispatch_count": value});
        let mut nodes = vec![
            json!({"instance_id": "a"}),
            count("b", json!(u64::MAX)),
            count("a", json!(7)),
            count("c", json!("x")),
        ];
        let before = nodes.clone();
        crate::services::dispatches::increment_active_dispatch_count(&mut nodes, "missing");
        assert_eq!(nodes, before);
        for id in ["a", "b", "c"] {
            crate::services::dispatches::increment_active_dispatch_count(&mut nodes, id);
        }
        let expected = [
            count("a", json!(1)),
            count("b", json!(u64::MAX)),
            count("a", json!(7)),
            count("c", json!(1)),
        ];
        assert_eq!(nodes, expected);
    }

    #[tokio::test]
    async fn wake_waiting_dispatch_outbox_pg_reassigns_wait_rows_fifo() {
        let label = "wait queue fifo pg";
        let pg = TestPg::fresh(label).await;
        let pool = &pg.pool;

        sqlx::query(
            "INSERT INTO worker_nodes (
                instance_id, hostname, process_id, role, effective_role, status,
                labels, capabilities, last_heartbeat_at, started_at, updated_at
             ) VALUES (
                'mac-mini-release', 'mac-mini', 100, 'auto', 'leader', 'online',
                $1, $2, NOW(), NOW(), NOW()
             )",
        )
        .bind(json!(["mac-mini"]))
        .bind(json!({"providers": ["codex"]}))
        .execute(pool)
        .await
        .unwrap();

        for (dispatch_id, age) in [
            ("dispatch-fifo-old", "2 minutes"),
            ("dispatch-fifo-young", "1 minute"),
        ] {
            sqlx::query(
                "INSERT INTO dispatch_outbox (
                    dispatch_id, action, status, required_capabilities,
                    wait_reason, wait_started_at, created_at
                 ) VALUES (
                    $1, 'notify', 'pending', $2,
                    'node cap wait', NOW() - ($3::INTERVAL), NOW() - ($3::INTERVAL)
                 )",
            )
            .bind(dispatch_id)
            .bind(json!({
                "providers": ["codex"],
                "preferred": {"labels": ["mac-mini"]}
            }))
            .bind(age)
            .execute(pool)
            .await
            .unwrap();
        }

        let mut config = ClusterConfig::default();
        config.nodes.insert(
            "mac-mini-release".to_string(),
            crate::config::ClusterNodeConfig {
                max_concurrent_dispatches: Some(1),
                ..crate::config::ClusterNodeConfig::default()
            },
        );

        let summary = wake_waiting_dispatch_outbox_pg(pool, &config, "test_fifo")
            .await
            .unwrap();
        assert_eq!(summary.reassigned, 1);
        assert_eq!(summary.still_waiting, 1);

        let rows: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT dispatch_id, claim_owner, wait_reason
               FROM dispatch_outbox
              WHERE dispatch_id IN ('dispatch-fifo-old', 'dispatch-fifo-young')
              ORDER BY created_at ASC, id ASC",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(rows[0].0, "dispatch-fifo-old");
        assert_eq!(rows[0].1.as_deref(), Some("mac-mini-release"));
        assert!(rows[0].2.is_none());
        assert_eq!(rows[1].0, "dispatch-fifo-young");
        assert!(rows[1].1.is_none());
        assert!(rows[1].2.is_some());

        pg.cleanup(label).await;
    }
}
