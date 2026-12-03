use chrono::{DateTime, Duration, Utc};
use serde_json::Value;
use sqlx::PgPool;

use super::{LatencyRangeResponse, LatencyScope, LatencyWindow, load_latency_range};
use crate::dispatch::test_support::DispatchPostgresTestDb;

/// Linear-interpolation percentile (PG `percentile_cont`) computed app-side.
fn reference_percentile(sorted: &[f64], fraction: f64) -> i64 {
    let position = fraction * (sorted.len() - 1) as f64;
    let lower = position.floor() as usize;
    let upper = position.ceil() as usize;
    let value = sorted[lower] + (sorted[upper] - sorted[lower]) * (position - lower as f64);
    value.round() as i64
}

async fn insert_turn(
    pool: &PgPool,
    turn_id: &str,
    agent_id: &str,
    channel_id: &str,
    thread_id: Option<&str>,
    finished_at: DateTime<Utc>,
    duration_ms: Option<i64>,
) {
    sqlx::query(
        "INSERT INTO turns (turn_id, channel_id, thread_id, agent_id, started_at, finished_at, duration_ms)
         VALUES ($1, $2, $3, $4, $5, $5, $6)",
    )
    .bind(turn_id)
    .bind(channel_id)
    .bind(thread_id)
    .bind(agent_id)
    .bind(finished_at)
    .bind(duration_ms)
    .execute(pool)
    .await
    .unwrap();
}

async fn insert_event(
    pool: &PgPool,
    event_type: &str,
    channel_id: &str,
    created_at: DateTime<Utc>,
    payload: Value,
) {
    sqlx::query(
        "INSERT INTO observability_events (event_type, channel_id, payload_json, created_at)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(event_type)
    .bind(channel_id)
    .bind(payload)
    .bind(created_at)
    .execute(pool)
    .await
    .unwrap();
}

async fn load(
    pool: &PgPool,
    window: LatencyWindow,
    scope: LatencyScope,
    agent_id: Option<&str>,
    now: DateTime<Utc>,
) -> Value {
    let body: LatencyRangeResponse =
        load_latency_range(pool, window, scope, agent_id.map(str::to_string), now)
            .await
            .unwrap();
    serde_json::to_value(body).unwrap()
}

fn bucket_counts(body: &Value) -> Vec<i64> {
    body["buckets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|bucket| bucket["count"].as_i64().unwrap())
        .collect()
}

#[tokio::test]
async fn latency_range_contract_buckets_percentiles_and_filters_pg() {
    let Some(db) = DispatchPostgresTestDb::try_create(
        "agentdesk_latency_range",
        "telemetry latency-range contract",
    )
    .await
    else {
        eprintln!("SOFT-SKIP: telemetry latency-range contract requires PostgreSQL");
        return;
    };
    let pool = db.connect_and_migrate().await;
    let now: DateTime<Utc> = "2026-12-03T10:30:00Z".parse().unwrap();
    let current_hour: DateTime<Utc> = "2026-12-03T10:00:00Z".parse().unwrap();

    sqlx::query("INSERT INTO agents (id, name, discord_channel_id) VALUES ('a1', 'A1', '111')")
        .execute(&pool)
        .await
        .unwrap();
    // a1: 101 turns in the current hour with irregular durations.
    let mut durations: Vec<f64> = (0..101_i64)
        .map(|i| ((i * 37) % 101 * 13 + 7) as f64)
        .collect();
    for (index, ms) in durations.iter().enumerate() {
        let at = current_hour + Duration::seconds(index as i64);
        insert_turn(
            &pool,
            &format!("a1-{index}"),
            "a1",
            "111",
            None,
            at,
            Some(*ms as i64),
        )
        .await;
    }
    durations.sort_by(f64::total_cmp);
    insert_turn(
        &pool,
        "a1-thread",
        "a1",
        "111",
        Some("333"),
        now - Duration::hours(3),
        None,
    )
    .await;
    insert_turn(
        &pool,
        "a2-recent",
        "a2",
        "222",
        None,
        now - Duration::minutes(135),
        Some(5_000),
    )
    .await;
    insert_turn(
        &pool,
        "a2-old",
        "a2",
        "222",
        None,
        now - Duration::hours(25),
        Some(9_000),
    )
    .await;

    // 24h turn, unfiltered: 24 hourly buckets ending at the current hour.
    let day = load(&pool, LatencyWindow::Day, LatencyScope::Turn, None, now).await;
    assert_eq!(day["target_ms"], 60_000);
    assert_eq!(day["bucket_ms"], 3_600_000);
    let buckets = day["buckets"].as_array().unwrap();
    assert_eq!(buckets.len(), 24);
    assert_eq!(buckets[0]["bucket_start"], "2026-12-02T11:00:00Z");
    assert_eq!(buckets[23]["bucket_start"], "2026-12-03T10:00:00Z");
    let latest = &buckets[23];
    assert_eq!(latest["count"], 101);
    assert_eq!(latest["p50_ms"], reference_percentile(&durations, 0.5));
    assert_eq!(latest["p95_ms"], reference_percentile(&durations, 0.95));
    assert_eq!(latest["max_ms"], *durations.last().unwrap() as i64);
    // 08:15 lands in the 08:00 bucket; NULL durations and the 25h-old row are skipped.
    assert_eq!(buckets[21]["bucket_start"], "2026-12-03T08:00:00Z");
    assert_eq!(buckets[21]["count"], 1);
    assert_eq!(buckets[21]["p95_ms"], 5_000);
    assert_eq!(bucket_counts(&day).iter().sum::<i64>(), 102);
    // Empty bucket keeps its slot with null percentiles.
    assert_eq!(buckets[0]["count"], 0);
    assert!(buckets[0]["p50_ms"].is_null() && buckets[0]["max_ms"].is_null());

    let a2 = load(
        &pool,
        LatencyWindow::Day,
        LatencyScope::Turn,
        Some("a2"),
        now,
    )
    .await;
    assert_eq!(bucket_counts(&a2).iter().sum::<i64>(), 1);
    assert_eq!(a2["agent_id"], "a2");

    // 7d: 28 six-hour buckets aligned to 00/06/12/18 KST (15/21/03/09 UTC).
    let week = load(&pool, LatencyWindow::Week, LatencyScope::Turn, None, now).await;
    let week_buckets = week["buckets"].as_array().unwrap();
    assert_eq!(week_buckets.len(), 28);
    assert_eq!(week["bucket_ms"], 21_600_000);
    assert_eq!(week_buckets[27]["bucket_start"], "2026-12-03T09:00:00Z");
    assert_eq!(week_buckets[0]["bucket_start"], "2026-11-26T15:00:00Z");
    assert_eq!(week_buckets[27]["count"], 101);
    assert_eq!(bucket_counts(&week).iter().sum::<i64>(), 103);

    // discord_relay: only bridge_latency_spans rows with a numeric relay span.
    let relay_at = now - Duration::minutes(10);
    for (channel, ms) in [("111", 200), ("111", 400), ("333", 600), ("222", 9_000)] {
        insert_event(
            &pool,
            "bridge_latency_spans",
            channel,
            relay_at,
            serde_json::json!({ "turn_start_to_first_relay_ms": ms }),
        )
        .await;
    }
    insert_event(
        &pool,
        "bridge_latency_spans",
        "111",
        relay_at,
        serde_json::json!({ "turn_start_to_first_relay_ms": null, "turn_start_to_first_output_ms": 5 }),
    )
    .await;
    insert_event(
        &pool,
        "relay_delivery",
        "111",
        relay_at,
        serde_json::json!({ "turn_start_to_first_relay_ms": 1 }),
    )
    .await;

    let relay = load(
        &pool,
        LatencyWindow::Day,
        LatencyScope::DiscordRelay,
        None,
        now,
    )
    .await;
    assert_eq!(relay["target_ms"], 30_000);
    assert_eq!(relay["scope"], "discord_relay");
    assert_eq!(relay["buckets"][23]["count"], 4);
    assert_eq!(relay["buckets"][23]["max_ms"], 9_000);
    // a1 = configured channel 111 + thread 333 its turns ran in.
    let relay_a1 = load(
        &pool,
        LatencyWindow::Day,
        LatencyScope::DiscordRelay,
        Some("a1"),
        now,
    )
    .await;
    assert_eq!(relay_a1["buckets"][23]["count"], 3);
    assert_eq!(relay_a1["buckets"][23]["p50_ms"], 400);
    assert_eq!(relay_a1["buckets"][23]["max_ms"], 600);

    pool.close().await;
    db.drop().await;
}
