use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod claim;
mod config_read;
pub use config_read::claim_task_dispatches;

#[cfg(any(test, feature = "test-support"))]
pub mod fixtures;
#[cfg(test)]
mod replay_tests;

#[derive(Debug, Clone, Deserialize)]
pub struct TaskDispatchClaimRequest {
    pub claim_owner: String,
    #[serde(default)]
    pub ttl_secs: Option<i64>,
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub to_agent_id: Option<String>,
    #[serde(default)]
    pub dispatch_type: Option<String>,
    #[serde(default)]
    pub lease_ttl_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskDispatchClaimOutcome {
    pub claimed: Vec<TaskDispatchClaim>,
    pub skipped: Vec<TaskDispatchClaimSkip>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskDispatchClaim {
    pub id: String,
    pub kanban_card_id: Option<String>,
    pub to_agent_id: Option<String>,
    pub dispatch_type: Option<String>,
    pub title: Option<String>,
    pub claim_owner: String,
    pub claim_expires_at: DateTime<Utc>,
    pub required_capabilities: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskDispatchClaimSkip {
    pub id: String,
    pub reasons: Vec<String>,
    pub required_capabilities: Option<Value>,
}

#[cfg(test)]
pub(crate) mod task_dispatch_claims_pg_tests {
    use super::claim::claim_task_dispatches_with_cluster_config;
    pub(super) use super::fixtures::*;
    use super::*;
    use serde_json::json;
    use sqlx::PgPool;
    use uuid::Uuid;

    struct TestPostgresDb {
        // Serializes this fixture's whole lifetime with the other PG fixtures in the process.
        _lifecycle: crate::db::postgres::PostgresTestLifecycleGuard,
        admin_url: String,
        database_url: String,
        database_name: String,
    }

    impl TestPostgresDb {
        /// A missing fixture base fails the test instead of passing silently,
        /// and every call below panics on error, so a broken server fails too.
        ///
        /// There is deliberately no host fallback. Inventing an address made
        /// this fixture connect to whatever Postgres happened to listen on the
        /// developer's loopback and create/drop databases there (#5218).
        async fn create() -> Self {
            let lifecycle = crate::db::postgres::lock_test_lifecycle();
            let base = crate::db::postgres::postgres_test_database_url_base()
                .expect("POSTGRES_TEST_DATABASE_URL_BASE required for task_dispatch_claims tests"); // agentdesk-audit: allow-unwrap — test-only fixture: a missing or unreachable PostgreSQL fails the test instead of passing silently
            let database_name =
                format!("agentdesk_task_dispatch_claims_{}", Uuid::new_v4().simple());
            let admin_url = format!("{base}/postgres");
            crate::db::postgres::create_test_database(
                &admin_url,
                &database_name,
                "task_dispatch_claims tests",
            )
            .await
            .expect("create task_dispatch_claims postgres test database");
            Self {
                _lifecycle: lifecycle,
                admin_url,
                database_url: format!("{base}/{database_name}"),
                database_name,
            }
        }

        async fn connect_and_migrate(&self) -> sqlx::PgPool {
            crate::db::postgres::connect_test_pool_and_migrate(
                &self.database_url,
                "task_dispatch_claims tests",
            )
            .await
            .expect("connect + migrate task_dispatch_claims postgres test db")
        }

        async fn drop(self) {
            crate::db::postgres::drop_test_database(
                &self.admin_url,
                &self.database_name,
                "task_dispatch_claims tests",
            )
            .await
            .expect("drop task_dispatch_claims postgres test database");
        }
    }

    #[tokio::test]
    async fn claim_rejects_capability_mismatch_and_claims_eligible_dispatch() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        sqlx::query(
            "INSERT INTO worker_nodes (
                instance_id, hostname, role, effective_role, status, labels, capabilities,
                last_heartbeat_at, started_at, updated_at
             )
             VALUES (
                'mac-book-release', 'mac-book', 'worker', 'worker', 'online',
                '[\"mac-book\"]'::jsonb,
                '{\"providers\":[\"codex\"],\"mcp\":{\"filesystem\":{\"healthy\":true}}}'::jsonb,
                NOW(), NOW(), NOW()
             )",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO agents (id, name) VALUES ('agent-1', 'Agent 1')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO kanban_cards (id, title) VALUES ('card-1', 'Card 1')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO task_dispatches (
                id, kanban_card_id, to_agent_id, dispatch_type, status, title,
                required_capabilities, created_at, updated_at
             )
             VALUES
                ('disp-ok', 'card-1', 'agent-1', 'implementation', 'pending', 'OK',
                 '{\"labels\":[\"mac-book\"],\"providers\":[\"codex\"]}'::jsonb, NOW(), NOW()),
                ('disp-skip', 'card-1', 'agent-1', 'implementation', 'pending', 'Skip',
                 '{\"labels\":[\"mac-mini\"]}'::jsonb, NOW(), NOW())",
        )
        .execute(&pool)
        .await
        .unwrap();

        let outcome = claim_task_dispatches(
            &pool,
            &TaskDispatchClaimRequest {
                claim_owner: "mac-book-release".to_string(),
                ttl_secs: Some(60),
                limit: Some(10),
                to_agent_id: None,
                dispatch_type: None,
                lease_ttl_secs: Some(60),
            },
        )
        .await
        .unwrap();

        assert_eq!(outcome.claimed.len(), 1);
        assert_eq!(outcome.claimed[0].id, "disp-ok");
        assert_eq!(outcome.skipped.len(), 1);
        assert_eq!(outcome.skipped[0].id, "disp-skip");
        assert!(
            outcome.skipped[0]
                .reasons
                .iter()
                .any(|reason| reason.contains("missing label"))
        );

        let status: String = sqlx::query_scalar("SELECT status FROM task_dispatches WHERE id = $1")
            .bind("disp-ok")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(status, "dispatched");
        let diagnostics: Option<Value> =
            sqlx::query_scalar("SELECT routing_diagnostics FROM task_dispatches WHERE id = $1")
                .bind("disp-skip")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(diagnostics.is_some());
        let routes = sqlx::query_as::<_, (String, Value)>(
            "SELECT entity_id, detail FROM audit_logs WHERE entity_type = 'task_dispatch'
                AND actor = 'system:dispatch-routing-v1' AND action = 'capability_route_selected'",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            routes,
            [(
                "disp-ok".to_owned(),
                json!({"agent_id": "agent-1", "eligible_candidates": 1})
            )]
        );

        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test]
    async fn claim_falls_back_when_preferred_node_semaphore_is_exhausted() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        seed_two_worker_nodes(&pool).await;
        seed_agent_and_card(&pool).await;
        seed_dispatch_with_required_capabilities(
            &pool,
            "disp-holder",
            "Holder",
            json!({"required": {"semaphores": ["ue_editor"]}}),
            "dispatched",
        )
        .await;
        seed_dispatch_with_required_capabilities(
            &pool,
            "disp-work",
            "Work",
            json!({
                "required": {"semaphores": ["ue_editor"]},
                "preferred": {"labels": ["mac-mini"]}
            }),
            "pending",
        )
        .await;
        seed_dispatch_semaphore_holding(
            &pool,
            "per-node",
            "mac-mini-release",
            "mac-mini-release",
            "disp-holder",
            600,
        )
        .await;

        sqlx::query("ALTER TABLE audit_logs ADD CHECK (action <> 'capability_route_selected')")
            .execute(&pool)
            .await
            .unwrap();
        let outcome = claim_task_dispatches_with_cluster_config(
            &pool,
            &TaskDispatchClaimRequest {
                claim_owner: "mac-book-release".to_string(),
                ttl_secs: Some(60),
                limit: Some(10),
                to_agent_id: None,
                dispatch_type: None,
                lease_ttl_secs: Some(60),
            },
            &cluster_config_with_semaphore(crate::config::ClusterSemaphoreScope::PerNode),
        )
        .await
        .unwrap();

        assert_eq!(outcome.claimed.len(), 1);
        assert_eq!(outcome.claimed[0].id, "disp-work");
        assert!(outcome.skipped.is_empty());
        let holder: String = sqlx::query_scalar(
            "SELECT holder_instance_id
             FROM dispatch_semaphore_holdings
             WHERE dispatch_id = 'disp-work'
               AND semaphore_name = 'ue_editor'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(holder, "mac-book-release");

        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test]
    async fn claim_acquires_first_per_node_semaphore_on_preferred_node() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        seed_two_worker_nodes(&pool).await;
        seed_agent_and_card(&pool).await;
        seed_dispatch_with_required_capabilities(
            &pool,
            "disp-first",
            "First",
            json!({
                "required": {"semaphores": ["ue_editor"]},
                "preferred": {"labels": ["mac-mini"]}
            }),
            "pending",
        )
        .await;

        let outcome = claim_task_dispatches_with_cluster_config(
            &pool,
            &TaskDispatchClaimRequest {
                claim_owner: "mac-mini-release".to_string(),
                ttl_secs: Some(60),
                limit: Some(10),
                to_agent_id: None,
                dispatch_type: None,
                lease_ttl_secs: Some(60),
            },
            &cluster_config_with_semaphore(crate::config::ClusterSemaphoreScope::PerNode),
        )
        .await
        .unwrap();

        assert_eq!(outcome.claimed.len(), 1);
        assert_eq!(outcome.claimed[0].id, "disp-first");
        assert!(outcome.skipped.is_empty());
        let holder: (String, String) = sqlx::query_as(
            "SELECT holder_instance_id, scope_key
             FROM dispatch_semaphore_holdings
             WHERE dispatch_id = 'disp-first'
               AND semaphore_name = 'ue_editor'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(holder.0, "mac-mini-release");
        assert_eq!(holder.1, "mac-mini-release");

        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test]
    async fn claim_waits_when_all_per_node_semaphore_slots_are_exhausted() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        seed_two_worker_nodes(&pool).await;
        seed_agent_and_card(&pool).await;
        seed_dispatch_with_required_capabilities(
            &pool,
            "disp-mini-holder",
            "Mini Holder",
            json!({"required": {"semaphores": ["ue_editor"]}}),
            "dispatched",
        )
        .await;
        seed_dispatch_with_required_capabilities(
            &pool,
            "disp-book-holder",
            "Book Holder",
            json!({"required": {"semaphores": ["ue_editor"]}}),
            "dispatched",
        )
        .await;
        seed_dispatch_with_required_capabilities(
            &pool,
            "disp-work",
            "Work",
            json!({"required": {"semaphores": ["ue_editor"]}}),
            "pending",
        )
        .await;
        seed_dispatch_semaphore_holding(
            &pool,
            "per-node",
            "mac-mini-release",
            "mac-mini-release",
            "disp-mini-holder",
            600,
        )
        .await;
        seed_dispatch_semaphore_holding(
            &pool,
            "per-node",
            "mac-book-release",
            "mac-book-release",
            "disp-book-holder",
            600,
        )
        .await;

        let outcome = claim_task_dispatches_with_cluster_config(
            &pool,
            &TaskDispatchClaimRequest {
                claim_owner: "mac-book-release".to_string(),
                ttl_secs: Some(60),
                limit: Some(10),
                to_agent_id: None,
                dispatch_type: None,
                lease_ttl_secs: Some(60),
            },
            &cluster_config_with_semaphore(crate::config::ClusterSemaphoreScope::PerNode),
        )
        .await
        .unwrap();

        assert!(outcome.claimed.is_empty());
        assert_eq!(outcome.skipped.len(), 1);
        assert_eq!(outcome.skipped[0].id, "disp-work");
        assert!(
            outcome.skipped[0]
                .reasons
                .iter()
                .any(|reason| reason.contains("exhausted"))
        );
        let status: String = sqlx::query_scalar("SELECT status FROM task_dispatches WHERE id = $1")
            .bind("disp-work")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(status, "pending");

        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test]
    async fn claim_waits_when_per_cluster_semaphore_is_exhausted() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        seed_two_worker_nodes(&pool).await;
        seed_agent_and_card(&pool).await;
        seed_dispatch_with_required_capabilities(
            &pool,
            "disp-holder",
            "Holder",
            json!({"required": {"semaphores": ["ue_editor"]}}),
            "dispatched",
        )
        .await;
        seed_dispatch_with_required_capabilities(
            &pool,
            "disp-work",
            "Work",
            json!({"required": {"semaphores": ["ue_editor"]}}),
            "pending",
        )
        .await;
        seed_dispatch_semaphore_holding(
            &pool,
            "per-cluster",
            "cluster",
            "mac-mini-release",
            "disp-holder",
            600,
        )
        .await;

        let outcome = claim_task_dispatches_with_cluster_config(
            &pool,
            &TaskDispatchClaimRequest {
                claim_owner: "mac-book-release".to_string(),
                ttl_secs: Some(60),
                limit: Some(10),
                to_agent_id: None,
                dispatch_type: None,
                lease_ttl_secs: Some(60),
            },
            &cluster_config_with_semaphore(crate::config::ClusterSemaphoreScope::PerCluster),
        )
        .await
        .unwrap();

        assert!(outcome.claimed.is_empty());
        assert_eq!(outcome.skipped.len(), 1);
        assert!(
            outcome.skipped[0]
                .reasons
                .iter()
                .any(|reason| reason.contains("exhausted"))
        );
        let status: String = sqlx::query_scalar("SELECT status FROM task_dispatches WHERE id = $1")
            .bind("disp-work")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(status, "pending");

        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test]
    async fn claim_reclaims_expired_semaphore_holding_before_acquire() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        seed_two_worker_nodes(&pool).await;
        seed_agent_and_card(&pool).await;
        seed_dispatch_with_required_capabilities(
            &pool,
            "disp-expired",
            "Expired",
            json!({"required": {"semaphores": ["ue_editor"]}}),
            "failed",
        )
        .await;
        seed_dispatch_with_required_capabilities(
            &pool,
            "disp-work",
            "Work",
            json!({
                "required": {"semaphores": ["ue_editor"]},
                "preferred": {"labels": ["mac-mini"]}
            }),
            "pending",
        )
        .await;
        seed_dispatch_semaphore_holding(
            &pool,
            "per-node",
            "mac-mini-release",
            "mac-mini-release",
            "disp-expired",
            -60,
        )
        .await;

        let outcome = claim_task_dispatches_with_cluster_config(
            &pool,
            &TaskDispatchClaimRequest {
                claim_owner: "mac-mini-release".to_string(),
                ttl_secs: Some(60),
                limit: Some(10),
                to_agent_id: None,
                dispatch_type: None,
                lease_ttl_secs: Some(60),
            },
            &cluster_config_with_semaphore(crate::config::ClusterSemaphoreScope::PerNode),
        )
        .await
        .unwrap();

        assert_eq!(outcome.claimed.len(), 1);
        assert_eq!(outcome.claimed[0].id, "disp-work");
        let expired_holdings: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)::BIGINT
             FROM dispatch_semaphore_holdings
             WHERE dispatch_id = 'disp-expired'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(expired_holdings, 0);
        let work_holder: String = sqlx::query_scalar(
            "SELECT holder_instance_id
             FROM dispatch_semaphore_holdings
             WHERE dispatch_id = 'disp-work'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(work_holder, "mac-mini-release");

        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test]
    async fn claim_does_not_reclaim_active_null_expiry_semaphore_holder() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        seed_two_worker_nodes(&pool).await;
        seed_agent_and_card(&pool).await;
        seed_dispatch_with_required_capabilities(
            &pool,
            "disp-holder",
            "Holder",
            json!({"required": {"semaphores": ["ue_editor"]}}),
            "dispatched",
        )
        .await;
        sqlx::query("UPDATE task_dispatches SET claim_expires_at = NULL WHERE id = $1")
            .bind("disp-holder")
            .execute(&pool)
            .await
            .unwrap();
        seed_dispatch_with_required_capabilities(
            &pool,
            "disp-work",
            "Work",
            json!({
                "required": {"semaphores": ["ue_editor"]},
                "preferred": {"labels": ["mac-mini"]}
            }),
            "pending",
        )
        .await;
        seed_dispatch_semaphore_holding(
            &pool,
            "per-node",
            "mac-mini-release",
            "mac-mini-release",
            "disp-holder",
            600,
        )
        .await;

        let outcome = claim_task_dispatches_with_cluster_config(
            &pool,
            &TaskDispatchClaimRequest {
                claim_owner: "mac-book-release".to_string(),
                ttl_secs: Some(60),
                limit: Some(10),
                to_agent_id: None,
                dispatch_type: None,
                lease_ttl_secs: Some(60),
            },
            &cluster_config_with_semaphore(crate::config::ClusterSemaphoreScope::PerNode),
        )
        .await
        .unwrap();

        assert_eq!(outcome.claimed.len(), 1);
        assert_eq!(outcome.claimed[0].id, "disp-work");
        let holder_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)::BIGINT
             FROM dispatch_semaphore_holdings
             WHERE dispatch_id = 'disp-holder'
               AND holder_instance_id = 'mac-mini-release'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(holder_count, 1);

        pool.close().await;
        pg_db.drop().await;
    }

    /// #5403 regression: an owner that is registered but has stopped
    /// heart-beating must say so in the skip reason. Before the fix the
    /// fallback ran `explain_capability_match`, which never reads the node's
    /// computed `status`, so the offline owner came back `eligible: true,
    /// reasons: []` and the operator was handed only "claim owner is not
    /// preferred route owner; selected unknown" — a route-preference story for
    /// a cluster that had no online node at all.
    #[tokio::test]
    async fn claim_skip_reason_reports_offline_claim_owner_instead_of_route_preference() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        seed_agent_and_card(&pool).await;
        seed_worker_node(&pool, "mac-mini-release", "mac-mini", 600).await;
        seed_dispatch_with_required_capabilities(
            &pool,
            "disp-offline-owner",
            "Offline owner",
            json!({"required": {"providers": ["codex"]}}),
            "pending",
        )
        .await;

        let outcome = claim_task_dispatches_with_cluster_config(
            &pool,
            &TaskDispatchClaimRequest {
                claim_owner: "mac-mini-release".to_string(),
                ttl_secs: Some(60),
                limit: Some(10),
                to_agent_id: None,
                dispatch_type: None,
                lease_ttl_secs: Some(60),
            },
            &crate::config::ClusterConfig::default(),
        )
        .await
        .unwrap(); // agentdesk-audit: allow-unwrap — PG test fixture; a broken step must fail the test

        assert!(outcome.claimed.is_empty());
        assert_eq!(outcome.skipped.len(), 1);
        assert_eq!(outcome.skipped[0].id, "disp-offline-owner");
        let reasons = &outcome.skipped[0].reasons;
        assert!(
            reasons.iter().any(|reason| reason.contains("offline")),
            "skip reason must name the offline owner node; got {reasons:?}"
        );
        assert!(
            reasons
                .iter()
                .any(|reason| reason.contains("no online worker node satisfies")),
            "an all-offline cluster must reach the no-online-node reason; got {reasons:?}"
        );
        assert!(
            !reasons
                .iter()
                .any(|reason| reason.contains("not preferred route owner")),
            "no route owner was selected, so the preference story must not be told; got {reasons:?}"
        );

        let (status, claim_owner): (String, Option<String>) =
            sqlx::query_as("SELECT status, claim_owner FROM task_dispatches WHERE id = $1")
                .bind("disp-offline-owner")
                .fetch_one(&pool)
                .await
                .unwrap(); // agentdesk-audit: allow-unwrap — PG test fixture; a broken step must fail the test
        assert_eq!(status, "pending");
        assert_eq!(claim_owner, None);
        let diagnostics: Option<Value> =
            sqlx::query_scalar("SELECT routing_diagnostics FROM task_dispatches WHERE id = $1")
                .bind("disp-offline-owner")
                .fetch_one(&pool)
                .await
                .unwrap(); // agentdesk-audit: allow-unwrap — PG test fixture; a broken step must fail the test
        let diagnostics = diagnostics.expect("offline-owner skip must persist routing diagnostics"); // agentdesk-audit: allow-unwrap — the skip path must have persisted diagnostics
        assert_eq!(
            diagnostics
                .get("decision")
                .and_then(|decision| decision.get("eligible")),
            Some(&Value::Bool(false)),
            "an offline owner is not an eligible route target; got {diagnostics}"
        );

        pool.close().await;
        pg_db.drop().await;
    }

    /// #5403 guard: the skip-reason work is diagnostics only. Every claim
    /// verdict below was captured against the pre-fix binary and must stay
    /// byte-identical — reasons may gain detail, but who claims what may not
    /// move.
    #[tokio::test]
    async fn claim_selection_verdicts_are_unchanged_by_skip_reason_diagnostics() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        seed_agent_and_card(&pool).await;

        let claimed_by_online_eligible_owner = run_claim_scenario(
            &pool,
            "disp-online-owner",
            json!({"required": {"providers": ["codex"]}}),
            &[("mac-mini-release", "mac-mini", 0)],
            "mac-mini-release",
        )
        .await;
        assert_eq!(
            claimed_by_online_eligible_owner,
            ScenarioVerdict::claimed_by("mac-mini-release"),
            "online eligible owner must still claim"
        );

        let offline_owner_alone = run_claim_scenario(
            &pool,
            "disp-offline-owner-alone",
            json!({"required": {"providers": ["codex"]}}),
            &[("mac-mini-release", "mac-mini", 600)],
            "mac-mini-release",
        )
        .await;
        assert_eq!(
            offline_owner_alone,
            ScenarioVerdict::skipped(),
            "offline owner must still skip and leave the dispatch pending"
        );

        let offline_owner_with_online_peer = run_claim_scenario(
            &pool,
            "disp-offline-owner-online-peer",
            json!({"required": {"providers": ["codex"]}}),
            &[
                ("mac-mini-release", "mac-mini", 600),
                ("mac-book-release", "mac-book", 0),
            ],
            "mac-mini-release",
        )
        .await;
        assert_eq!(
            offline_owner_with_online_peer,
            ScenarioVerdict::skipped(),
            "offline owner must still skip while an online peer is the route owner"
        );

        let owner = "ghost-release";
        let peer = &[("mac-book-release", "mac-book", 0)];
        let claimed = || ScenarioVerdict::claimed_by(owner);
        for (id, required, expected) in [
            (
                "disp-unregistered-owner",
                Some(json!({"required": {"providers": ["codex"]}})),
                ScenarioVerdict::skipped(),
            ),
            ("disp-sql-null", None, claimed()),
            ("disp-json-null", Some(Value::Null), claimed()),
            ("disp-empty-object", Some(json!({})), claimed()),
            (
                "disp-empty-array",
                Some(json!([])),
                ScenarioVerdict::skipped(),
            ),
        ] {
            let verdict = run_claim_scenario(&pool, id, required, peer, owner).await;
            assert_eq!(verdict, expected, "{id}");
        }

        let capability_mismatch = run_claim_scenario(
            &pool,
            "disp-capability-mismatch",
            json!({"required": {"labels": ["mac-mini"]}}),
            peer,
            "mac-book-release",
        )
        .await;
        assert_eq!(
            capability_mismatch,
            ScenarioVerdict::skipped(),
            "capability mismatch must still skip"
        );

        pool.close().await;
        pg_db.drop().await;
    }

    #[derive(Debug, PartialEq, Eq)]
    struct ScenarioVerdict {
        claimed_ids: Vec<String>,
        skipped_ids: Vec<String>,
        status: String,
        claim_owner: Option<String>,
    }

    impl ScenarioVerdict {
        fn claimed_by(owner: &str) -> Self {
            Self {
                claimed_ids: vec!["<scenario>".to_string()],
                skipped_ids: Vec::new(),
                status: "dispatched".to_string(),
                claim_owner: Some(owner.to_string()),
            }
        }

        fn skipped() -> Self {
            Self {
                claimed_ids: Vec::new(),
                skipped_ids: vec!["<scenario>".to_string()],
                status: "pending".to_string(),
                claim_owner: None,
            }
        }
    }

    /// Runs one claim round against a freshly seeded registry and returns the
    /// verdict only — dispatch ids are normalized to `<scenario>` so the
    /// expectations read as the routing outcome rather than as fixture names.
    async fn run_claim_scenario(
        pool: &PgPool,
        dispatch_id: &str,
        required_capabilities: impl Into<Option<Value>>,
        nodes: &[(&str, &str, i64)],
        claim_owner: &str,
    ) -> ScenarioVerdict {
        sqlx::query("DELETE FROM task_dispatches")
            .execute(pool)
            .await
            .unwrap(); // agentdesk-audit: allow-unwrap — PG test fixture; a broken step must fail the test
        sqlx::query("DELETE FROM worker_nodes")
            .execute(pool)
            .await
            .unwrap(); // agentdesk-audit: allow-unwrap — PG test fixture; a broken step must fail the test
        for (instance_id, label, heartbeat_age_secs) in nodes {
            seed_worker_node(pool, instance_id, label, *heartbeat_age_secs).await;
        }
        let required = required_capabilities.into();
        seed_dispatch_with_required_capabilities(
            pool,
            dispatch_id,
            "Scenario",
            required.clone().unwrap_or(Value::Null),
            "pending",
        )
        .await;
        if required.is_none() {
            sqlx::query("UPDATE task_dispatches SET required_capabilities = NULL WHERE id = $1")
                .bind(dispatch_id)
                .execute(pool)
                .await
                .expect("seed SQL NULL capabilities");
        }

        let outcome = claim_task_dispatches_with_cluster_config(
            pool,
            &TaskDispatchClaimRequest {
                claim_owner: claim_owner.to_string(),
                ttl_secs: Some(60),
                limit: Some(10),
                to_agent_id: None,
                dispatch_type: None,
                lease_ttl_secs: Some(60),
            },
            &crate::config::ClusterConfig::default(),
        )
        .await
        .unwrap(); // agentdesk-audit: allow-unwrap — PG test fixture; a broken step must fail the test

        for claim in &outcome.claimed {
            assert_eq!(claim.required_capabilities, required, "{dispatch_id}");
        }
        for skip in &outcome.skipped {
            assert_eq!(skip.required_capabilities, required, "{dispatch_id}");
        }
        let (status, claim_owner): (String, Option<String>) =
            sqlx::query_as("SELECT status, claim_owner FROM task_dispatches WHERE id = $1")
                .bind(dispatch_id)
                .fetch_one(pool)
                .await
                .unwrap(); // agentdesk-audit: allow-unwrap — PG test fixture; a broken step must fail the test
        let normalize = |ids: Vec<String>| {
            ids.into_iter()
                .map(|id| {
                    if id == dispatch_id {
                        "<scenario>".to_string()
                    } else {
                        id
                    }
                })
                .collect::<Vec<_>>()
        };
        ScenarioVerdict {
            claimed_ids: normalize(
                outcome
                    .claimed
                    .iter()
                    .map(|claim| claim.id.clone())
                    .collect(),
            ),
            skipped_ids: normalize(outcome.skipped.iter().map(|skip| skip.id.clone()).collect()),
            status,
            claim_owner,
        }
    }

    async fn seed_two_worker_nodes(pool: &PgPool) {
        sqlx::query(
            "INSERT INTO worker_nodes (
                instance_id, hostname, role, effective_role, status, labels, capabilities,
                last_heartbeat_at, started_at, updated_at
             )
             VALUES
                (
                    'mac-mini-release', 'mac-mini', 'worker', 'worker', 'online',
                    '[\"mac-mini\"]'::jsonb, '{\"providers\":[\"codex\"]}'::jsonb,
                    NOW(), NOW(), NOW()
                ),
                (
                    'mac-book-release', 'mac-book', 'worker', 'worker', 'online',
                    '[\"mac-book\"]'::jsonb, '{\"providers\":[\"codex\"]}'::jsonb,
                    NOW() - INTERVAL '1 second', NOW(), NOW()
                )",
        )
        .execute(pool)
        .await
        .unwrap();
    }

    pub(crate) async fn seed_dispatch_semaphore_holding(
        pool: &PgPool,
        scope: &str,
        scope_key: &str,
        holder_instance_id: &str,
        dispatch_id: &str,
        ttl_secs: i64,
    ) {
        sqlx::query(
            "INSERT INTO dispatch_semaphore_holdings (
                semaphore_name, scope, scope_key, slot_index, holder_instance_id,
                dispatch_id, expires_at
             )
             VALUES (
                'ue_editor', $1, $2, 0, $3, $4,
                NOW() + ($5::BIGINT * INTERVAL '1 second')
             )",
        )
        .bind(scope)
        .bind(scope_key)
        .bind(holder_instance_id)
        .bind(dispatch_id)
        .bind(ttl_secs)
        .execute(pool)
        .await
        .unwrap();
    }

    fn cluster_config_with_semaphore(
        scope: crate::config::ClusterSemaphoreScope,
    ) -> crate::config::ClusterConfig {
        let mut config = crate::config::ClusterConfig::default();
        config.semaphores.insert(
            "ue_editor".to_string(),
            crate::config::ClusterSemaphoreConfig { capacity: 1, scope },
        );
        config
    }
}
