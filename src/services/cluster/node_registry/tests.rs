use super::{
    ClusterRole, ClusterRuntime, auto_node_can_attempt_leadership, current_intake_retry_config,
    explain_capability_match, resolve_instance_id, select_capability_route,
    should_wake_wait_queue_after_node_join,
};
use crate::config::{ClusterConfig, Config};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[test]
fn intake_retry_tick_reads_each_hot_reload_snapshot() {
    let mut config = Config::default();
    config.cluster.intake_routing.enabled = true;
    config.cluster.intake_routing.mode = crate::config::ClusterIntakeRoutingMode::Enforce;
    for (mode, expected) in [
        (crate::config::ClusterIntakeRoutingMode::Enforce, true),
        (crate::config::ClusterIntakeRoutingMode::Observe, false),
        (crate::config::ClusterIntakeRoutingMode::Enforce, true),
    ] {
        config.cluster.intake_routing.mode = mode;
        crate::config_live_reload::install(config.clone());
        assert_eq!(current_intake_retry_config().is_some(), expected);
    }
}

#[test]
fn configured_instance_id_wins() {
    let config = ClusterConfig {
        instance_id: Some("mac-mini-release".to_string()),
        ..ClusterConfig::default()
    };
    assert_eq!(resolve_instance_id(&config), "mac-mini-release");
}

#[test]
fn node_join_wake_runs_only_on_leader() {
    let leader = AtomicBool::new(true);
    assert!(should_wake_wait_queue_after_node_join(&leader));

    leader.store(false, Ordering::Release);
    assert!(!should_wake_wait_queue_after_node_join(&leader));
}

#[test]
fn auto_node_leadership_requires_configured_gateway_token() {
    let mut config = Config::default();
    config.cluster.enabled = true;
    config.cluster.role = ClusterRole::Auto;
    config.discord.bots.clear();

    assert!(!auto_node_can_attempt_leadership(&config));

    config.discord.bots.insert(
        "codex".to_string(),
        crate::config::BotConfig {
            token: Some("   ".to_string()),
            provider: Some("codex".to_string()),
            ..crate::config::BotConfig::default()
        },
    );
    assert!(!auto_node_can_attempt_leadership(&config));

    config.discord.bots.get_mut("codex").unwrap().token = Some("token".to_string());
    assert!(auto_node_can_attempt_leadership(&config));
}

#[tokio::test]
async fn wait_until_leader_follows_late_leadership_transition() {
    let leader_active = Arc::new(AtomicBool::new(false));
    let runtime = ClusterRuntime {
        enabled: true,
        instance_id: "test-node".to_string(),
        configured_role: ClusterRole::Auto,
        effective_role: ClusterRole::Runner,
        leader_active: leader_active.clone(),
    };
    let wait = tokio::spawn({
        let runtime = runtime.clone();
        async move { runtime.wait_until_leader().await }
    });

    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!wait.is_finished());
    leader_active.store(true, Ordering::Release);
    tokio::time::timeout(Duration::from_secs(2), wait)
        .await
        .expect("wait_until_leader should observe leadership")
        .expect("wait task should not panic");
}

#[test]
fn capability_match_accepts_labels_providers_and_healthy_mcp() {
    let node = json!({
        "instance_id": "mac-book-release",
        "labels": ["mac-book"],
        "capabilities": {
            "providers": ["codex"],
            "mcp": {"filesystem": {"healthy": true}}
        }
    });
    let required = json!({
        "labels": ["mac-book"],
        "providers": ["codex"],
        "mcp": {"filesystem": {"healthy": true}}
    });

    let decision = explain_capability_match(&node, &required);
    assert!(decision.eligible, "{:?}", decision.reasons);
}

#[test]
fn capability_match_reports_exclusion_reasons() {
    let node = json!({
        "instance_id": "mac-mini-release",
        "labels": ["mac-mini"],
        "capabilities": {
            "providers": ["claude"],
            "mcp": {"filesystem": {"healthy": false}}
        }
    });
    let required = json!({
        "labels": ["mac-book"],
        "providers": ["codex"],
        "mcp": {"filesystem": {"healthy": true}, "unreal": true}
    });

    let decision = explain_capability_match(&node, &required);
    assert!(!decision.eligible);
    assert!(
        decision
            .reasons
            .iter()
            .any(|reason| reason.contains("mac-book"))
    );
    assert!(
        decision
            .reasons
            .iter()
            .any(|reason| reason.contains("codex"))
    );
    assert!(
        decision
            .reasons
            .iter()
            .any(|reason| reason.contains("filesystem"))
    );
    assert!(
        decision
            .reasons
            .iter()
            .any(|reason| reason.contains("unreal"))
    );
}

#[test]
fn required_namespace_remains_hard_and_preferred_namespace_is_soft() {
    let mac_mini = json!({
        "instance_id": "mac-mini-release",
        "status": "online",
        "labels": ["mac-mini"],
        "capabilities": {"providers": ["codex"]},
        "last_heartbeat_at": "2026-05-03T00:00:00Z"
    });
    let mac_book = json!({
        "instance_id": "mac-book-release",
        "status": "online",
        "labels": ["mac-book"],
        "capabilities": {"providers": ["claude"]},
        "last_heartbeat_at": "2026-05-03T00:00:01Z"
    });
    let route = json!({
        "required": {"providers": ["codex"]},
        "preferred": {"labels": ["mac-book"]}
    });

    let candidates = select_capability_route(&[mac_mini, mac_book], &route);
    assert_eq!(candidates.len(), 1);
    assert_eq!(
        candidates[0].decision.instance_id.as_deref(),
        Some("mac-mini-release")
    );
    assert_eq!(candidates[0].score, 0);
}

#[test]
fn preferred_label_ranks_online_match_but_falls_back_to_online_candidate() {
    let offline_preferred = json!({
        "instance_id": "mac-book-release",
        "status": "offline",
        "labels": ["mac-book"],
        "capabilities": {"providers": ["codex"]},
        "last_heartbeat_at": "2026-05-03T00:00:02Z"
    });
    let fallback = json!({
        "instance_id": "mac-mini-release",
        "status": "online",
        "labels": ["mac-mini"],
        "capabilities": {"providers": ["codex"]},
        "last_heartbeat_at": "2026-05-03T00:00:01Z"
    });
    let preferred_online = json!({
        "instance_id": "mac-book-release",
        "status": "online",
        "labels": ["mac-book"],
        "capabilities": {"providers": ["codex"]},
        "last_heartbeat_at": "2026-05-03T00:00:02Z"
    });
    let route = json!({"preferred": {"labels": ["mac-book"]}});

    let fallback_candidates =
        select_capability_route(&[offline_preferred, fallback.clone()], &route);
    assert_eq!(
        fallback_candidates[0].decision.instance_id.as_deref(),
        Some("mac-mini-release")
    );
    assert_eq!(fallback_candidates[0].score, 0);

    let preferred_candidates = select_capability_route(&[fallback, preferred_online], &route);
    assert_eq!(
        preferred_candidates[0].decision.instance_id.as_deref(),
        Some("mac-book-release")
    );
    assert_eq!(preferred_candidates[0].score, 1);
}

#[test]
fn preferred_label_order_beats_newer_heartbeat() {
    let first_label = json!({
        "instance_id": "mac-book-release",
        "status": "online",
        "labels": ["mac-book"],
        "capabilities": {"providers": ["codex"]},
        "last_heartbeat_at": "2026-05-03T00:00:01Z"
    });
    let second_label_newer = json!({
        "instance_id": "mac-mini-release",
        "status": "online",
        "labels": ["mac-mini"],
        "capabilities": {"providers": ["codex"]},
        "last_heartbeat_at": "2026-05-03T00:00:02Z"
    });
    let route = json!({"preferred": {"labels": ["mac-book", "mac-mini"]}});

    let candidates = select_capability_route(&[second_label_newer, first_label], &route);
    assert_eq!(
        candidates[0].decision.instance_id.as_deref(),
        Some("mac-book-release")
    );
    assert!(candidates[0].score > candidates[1].score);
}

#[test]
fn equally_preferred_candidates_tie_break_by_latest_heartbeat() {
    let stale = json!({
        "instance_id": "mac-mini-release",
        "status": "online",
        "labels": ["mac"],
        "capabilities": {"providers": ["codex"]},
        "last_heartbeat_at": "2026-05-03T00:00:01Z"
    });
    let fresh = json!({
        "instance_id": "mac-book-release",
        "status": "online",
        "labels": ["mac"],
        "capabilities": {"providers": ["codex"]},
        "last_heartbeat_at": "2026-05-03T00:00:02Z"
    });
    let route = json!({"preferred": {"labels": ["mac"]}});

    let candidates = select_capability_route(&[stale, fresh], &route);
    assert_eq!(
        candidates[0].decision.instance_id.as_deref(),
        Some("mac-book-release")
    );
}

async fn boot_row(pool: &sqlx::PgPool) -> (i32, i64, serde_json::Value) {
    let row = sqlx::query(
        "SELECT process_id, started_at, capabilities FROM worker_nodes WHERE instance_id='boot-row'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    use sqlx::Row;
    let started: chrono::DateTime<chrono::Utc> = row.get("started_at");
    (
        row.get("process_id"),
        started.timestamp_millis(),
        row.get("capabilities"),
    )
}

#[tokio::test]
async fn registration_row_carries_one_boot_pg() {
    let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let boot = crate::services::process_boot::initialize();
    let old_ms = 1_777_593_600_000; // 2026-05-01T00:00:00Z
    sqlx::query("INSERT INTO worker_nodes (instance_id, process_id, status, capabilities, last_heartbeat_at, started_at) VALUES ('boot-row', 1, 'online', $1, NOW(), to_timestamp($2::BIGINT / 1000.0))")
        .bind(json!({"running_build": {"boot_id": "old"}}))
        .bind(old_ms)
        .execute(&pool)
        .await
        .unwrap();
    // A capability refresh before this boot's first upsert keeps the old boot's values together.
    super::refresh_worker_node_runtime_capabilities(&pool, "boot-row")
        .await
        .unwrap();
    let (pid, started, capabilities) = boot_row(&pool).await;
    assert_eq!((pid, started), (1, old_ms));
    assert_eq!(capabilities["running_build"]["boot_id"], "old");
    let (labels, base) = (json!([]), json!({}));
    let register = || {
        super::upsert_worker_node(
            &pool,
            "boot-row",
            "host",
            4242,
            ClusterRole::Hub,
            ClusterRole::Hub,
            &labels,
            &base,
        )
    };
    register().await.unwrap();
    let (pid, started, capabilities) = boot_row(&pool).await;
    assert_eq!((pid, started), (4242, boot.started_at_ms));
    assert_eq!(capabilities["running_build"]["boot_id"], boot.id.as_str());
    sqlx::query("DELETE FROM worker_nodes WHERE instance_id='boot-row'")
        .execute(&pool)
        .await
        .unwrap();
    register().await.unwrap();
    assert_eq!(boot_row(&pool).await.1, boot.started_at_ms);
    pool.close().await;
    fixture.drop().await;
}

mod leader_lease {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use futures::future::BoxFuture;
    use sqlx::PgPool;

    use super::super::{CLUSTER_LEADER_ADVISORY_LOCK_ID, LeaderLease};
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use crate::db::postgres::AdvisoryLockLease;

    const PREFERRED: &str = "preferred";
    const BACKUP: &str = "backup";
    const HEARTBEAT_SECS: u64 = 10;

    fn no_workers() -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    async fn try_leader_lock(pool: &PgPool) -> Option<AdvisoryLockLease> {
        AdvisoryLockLease::try_acquire(pool, CLUSTER_LEADER_ADVISORY_LOCK_ID, "cluster-leader-test")
            .await
            .expect("attempt cluster leader lock")
    }

    async fn lock_pid(pool: &PgPool, granted: bool) -> Option<i32> {
        sqlx::query_scalar(
            "SELECT pid FROM pg_locks
         WHERE locktype = 'advisory'
           AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
           AND classid = 0 AND objid = $1::bigint::oid AND objsubid = 1
           AND granted = $2",
        )
        .bind(CLUSTER_LEADER_ADVISORY_LOCK_ID)
        .bind(granted)
        .fetch_optional(pool)
        .await
        .expect("inspect cluster leader lock")
    }

    #[tokio::test]
    async fn backup_acquires_on_first_heartbeat_after_preferred_loses_lease_pg() {
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let mut preferred_lease = try_leader_lock(&pool).await.expect("preferred holds lease");
        let active = Arc::new(AtomicBool::new(false));
        let mut backup = LeaderLease::new(
            None,
            Some(PREFERRED),
            BACKUP,
            true,
            active.clone(),
            no_workers,
        );
        backup.on_heartbeat(&pool, BACKUP, HEARTBEAT_SECS).await;
        assert!(!active.load(Ordering::Acquire));

        let preferred_pid = lock_pid(&pool, true)
            .await
            .expect("preferred lease backend");
        let terminated: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1, 5000)")
            .bind(preferred_pid)
            .fetch_one(&pool)
            .await
            .expect("terminate preferred lease backend");
        assert!(terminated);
        assert!(preferred_lease.keepalive().await.is_err());

        backup.on_heartbeat(&pool, BACKUP, HEARTBEAT_SECS).await;
        assert!(active.load(Ordering::Acquire));
        assert!(try_leader_lock(&pool).await.is_none());

        drop(backup);
        drop(preferred_lease);
        pool.close().await;
        db.drop().await;
    }

    static FENCE_OBSERVATION: Mutex<Option<(PgPool, Arc<AtomicBool>)>> = Mutex::new(None);

    fn observe_fenced_workers_before_unlock() -> BoxFuture<'static, ()> {
        let (pool, active) = FENCE_OBSERVATION
            .lock()
            .unwrap()
            .take()
            .expect("install handback observation");
        Box::pin(async move {
            assert!(!active.load(Ordering::Acquire));
            assert!(lock_pid(&pool, true).await.is_some());
            assert!(lock_pid(&pool, false).await.is_some());
        })
    }

    async fn publish_preferred_heartbeat(pool: &PgPool, age_ms: i64) {
        sqlx::query(
            "INSERT INTO worker_nodes (instance_id, process_id, last_heartbeat_at, started_at)
         VALUES ($1, $2, NOW() - ($3::bigint * INTERVAL '1 millisecond'),
                 NOW() - INTERVAL '1 minute')
         ON CONFLICT (instance_id) DO UPDATE
             SET last_heartbeat_at = EXCLUDED.last_heartbeat_at",
        )
        .bind(PREFERRED)
        .bind(std::process::id() as i32)
        .bind(age_ms)
        .execute(pool)
        .await
        .expect("write preferred heartbeat");
    }

    #[tokio::test]
    async fn preferred_returns_after_two_advancing_heartbeats_and_backup_fences_first_pg() {
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let backup_lease = try_leader_lock(&pool).await.expect("backup holds lease");
        let backup_active = Arc::new(AtomicBool::new(true));
        let mut backup = LeaderLease::new(
            Some(backup_lease),
            Some(PREFERRED),
            BACKUP,
            true,
            backup_active.clone(),
            observe_fenced_workers_before_unlock,
        );
        let preferred_active = Arc::new(AtomicBool::new(false));
        let preferred_task = tokio::spawn({
            let pool = pool.clone();
            let active = preferred_active.clone();
            async move {
                let mut preferred = LeaderLease::new(
                    None,
                    Some(PREFERRED),
                    PREFERRED,
                    true,
                    active.clone(),
                    no_workers,
                );
                let mut interval = tokio::time::interval(Duration::from_millis(10));
                while !active.load(Ordering::Acquire) {
                    preferred
                        .wait_until_heartbeat(&pool, PREFERRED, &mut interval)
                        .await;
                }
                preferred
            }
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while lock_pid(&pool, false).await.is_none() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("preferred has queued for the leader lock");
        assert!(!preferred_active.load(Ordering::Acquire));

        *FENCE_OBSERVATION.lock().unwrap() = Some((pool.clone(), backup_active.clone()));
        publish_preferred_heartbeat(&pool, 1_500).await;
        backup.on_heartbeat(&pool, BACKUP, HEARTBEAT_SECS).await;
        assert!(backup_active.load(Ordering::Acquire), "one heartbeat");

        backup.on_heartbeat(&pool, BACKUP, HEARTBEAT_SECS).await;
        assert!(backup_active.load(Ordering::Acquire), "same heartbeat");

        publish_preferred_heartbeat(&pool, 750).await;
        backup.on_heartbeat(&pool, BACKUP, HEARTBEAT_SECS).await;
        assert!(backup_active.load(Ordering::Acquire), "streak restarted");

        publish_preferred_heartbeat(&pool, 0).await;
        backup.on_heartbeat(&pool, BACKUP, HEARTBEAT_SECS).await;
        assert!(!backup_active.load(Ordering::Acquire));
        assert!(FENCE_OBSERVATION.lock().unwrap().is_none());
        let preferred = tokio::time::timeout(Duration::from_secs(5), preferred_task)
            .await
            .expect("preferred wakes promptly after backup unlock")
            .expect("preferred lease task succeeds");
        assert!(preferred_active.load(Ordering::Acquire));
        assert!(try_leader_lock(&pool).await.is_none());

        drop(preferred);
        drop(backup);
        pool.close().await;
        db.drop().await;
    }
}
