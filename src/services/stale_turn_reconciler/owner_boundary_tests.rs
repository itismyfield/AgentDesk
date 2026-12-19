use super::*;
use crate::db::test_postgres_db::TestPostgresDb;

pub(crate) async fn frozen_clock_pool(pool: &PgPool) -> PgPool {
    sqlx::raw_sql("CREATE SCHEMA owner_clock; CREATE FUNCTION owner_clock.now() RETURNS timestamptz LANGUAGE sql IMMUTABLE AS $$ SELECT timestamptz '2026-11-01 00:00:00+00' $$;")
        .execute(pool).await.unwrap();
    sqlx::postgres::PgPoolOptions::new()
        .connect_with(
            pool.connect_options()
                .as_ref()
                .clone()
                .options([("search_path", "owner_clock,public,pg_catalog")]),
        )
        .await
        .unwrap()
}

async fn seed(pool: &PgPool, key: &str, age: Option<i64>, dispatch: Option<&str>) {
    sqlx::query("INSERT INTO sessions (session_key, provider, status, active_dispatch_id, last_heartbeat) VALUES ($1, 'claude', 'turn_active', $2, NOW() - ($3::bigint * INTERVAL '1 second'))")
        .bind(key).bind(dispatch).bind(age).execute(pool).await.unwrap();
}

async fn status(pool: &PgPool, key: &str) -> String {
    sqlx::query_scalar("SELECT status FROM sessions WHERE session_key = $1")
        .bind(key)
        .fetch_one(pool)
        .await
        .unwrap()
}

fn episode(id: u64) -> InflightObservation {
    InflightObservation::Present(
        crate::services::stale_turn_reconciler::InflightEpisodeIdentity {
            started_at: "2026-11-01 00:00:00".into(),
            user_msg_id: id,
            turn_nonce: Some(format!("turn-{id}")),
            turn_start_offset: None,
        },
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automatic_owner_preserves_the_four_policy_counterexamples_pg() {
    let db = TestPostgresDb::create().await;
    let original = db.connect_and_migrate().await;
    let pool = frozen_clock_pool(&original).await;
    for (key, age, dispatch) in [
        ("six-minute-missing", 360, None),
        ("eleven-minute-dispatch", 660, Some("pending-dispatch")),
        ("thirty-one-minute-ambiguous", 1860, None),
        ("eleven-minute-ready-inflight", 660, None),
    ] {
        seed(&pool, key, Some(age), dispatch).await;
    }
    let result = reconcile_stale_turns_matching_with_warrant_pg(
        &pool,
        None,
        |key, _| match key {
            "thirty-one-minute-ambiguous" => IndependentLiveness::LiveOrAmbiguous,
            "eleven-minute-ready-inflight" => IndependentLiveness::ReadyForInput,
            _ => IndependentLiveness::NoPane,
        },
        |key, _| {
            if key == "eleven-minute-ready-inflight" {
                episode(1)
            } else {
                InflightObservation::Absent
            }
        },
        Some((None, AxisBSite::PolicyTickStaleSweep)),
    )
    .await
    .unwrap();
    assert_eq!(result.reconciled, 2);
    for (key, expected) in [
        ("six-minute-missing", "idle"),
        ("eleven-minute-dispatch", "turn_active"),
        ("thirty-one-minute-ambiguous", "turn_active"),
        ("eleven-minute-ready-inflight", "idle"),
    ] {
        assert_eq!(status(&pool, key).await, expected, "{key}");
    }
    pool.close().await;
    original.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automatic_owner_strict_five_minute_and_null_boundary_pg() {
    let db = TestPostgresDb::create().await;
    let original = db.connect_and_migrate().await;
    let pool = frozen_clock_pool(&original).await;
    for (key, age) in [
        ("before", Some(299)),
        ("equal", Some(300)),
        ("after", Some(301)),
        ("null", None),
    ] {
        seed(&pool, key, age, None).await;
    }
    assert_eq!(
        reconcile_stale_turns_matching_with_warrant_pg(
            &pool,
            None,
            |_, _| IndependentLiveness::NoPane,
            |_, _| InflightObservation::Absent,
            Some((None, AxisBSite::BootReconcileSweep)),
        )
        .await
        .unwrap()
        .reconciled,
        1
    );
    for (key, expected) in [
        ("before", "turn_active"),
        ("equal", "turn_active"),
        ("after", "idle"),
        ("null", "turn_active"),
    ] {
        assert_eq!(status(&pool, key).await, expected, "{key}");
    }
    pool.close().await;
    original.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn policy_maintenance_clears_only_its_counters_on_the_shared_pool_pg() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let db = TestPostgresDb::create().await;
    let observer = db.connect_and_migrate().await;
    let connections = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&connections);
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .after_connect(move |_, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        })
        .connect_with((*observer.connect_options()).clone())
        .await
        .unwrap();
    seed(&pool, "policy-fresh", Some(60), None).await;
    sqlx::query(
        "INSERT INTO kv_meta(key, value) VALUES
            ('deadlock_check:policy-fresh', '1'),
            ('deadlock_check:policy-inactive', '1'),
            ('deadlock_history:fixture:0', '1'),
            ('deadlock_history:fixture:9000000000000', '1'),
            ('unrelated:fixture', '1')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let original = connections.load(Ordering::SeqCst);
    maintain_policy_sessions_pg(&pool).await.unwrap();
    assert_eq!(connections.load(Ordering::SeqCst), original);
    let keys: Vec<String> = sqlx::query_scalar(
        "SELECT key FROM kv_meta
         WHERE key LIKE 'deadlock_%' OR key = 'unrelated:fixture'
         ORDER BY key",
    )
    .fetch_all(&observer)
    .await
    .unwrap();
    assert_eq!(
        keys,
        [
            "deadlock_history:fixture:9000000000000",
            "unrelated:fixture"
        ]
    );
    assert_eq!(status(&pool, "policy-fresh").await, "turn_active");

    pool.close().await;
    observer.close().await;
    db.drop().await;
}
