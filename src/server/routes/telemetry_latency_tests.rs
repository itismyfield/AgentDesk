use chrono::{DateTime, Duration, Utc};

static RED_FAILS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
macro_rules! soft_eq {
    ($l:expr, $r:expr) => {{
        let (l, r) = (&$l, &$r);
        if l != r {
            RED_FAILS.lock().unwrap().push(format!("line {}: {} = {:?}, want {:?}", line!(), stringify!($l), l, r));
        }
    }};
}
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
    finished_at: DateTime<Utc>,
    duration_ms: Option<i64>,
) {
    sqlx::query(
        "INSERT INTO turns (turn_id, channel_id, agent_id, started_at, finished_at, duration_ms)
         VALUES ($1, $2, $3, $4, $4, $5)",
    )
    .bind(turn_id)
    .bind(channel_id)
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
    turn_id: Option<&str>,
    created_at: DateTime<Utc>,
    payload: Value,
) {
    sqlx::query(
        "INSERT INTO observability_events (event_type, channel_id, turn_id, payload_json, created_at)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(event_type)
    .bind(channel_id)
    .bind(turn_id)
    .bind(payload)
    .bind(created_at)
    .execute(pool)
    .await
    .unwrap();
}

async fn relay_event(
    pool: &PgPool,
    channel_id: &str,
    turn_id: Option<&str>,
    at: DateTime<Utc>,
    ms: i64,
) {
    let payload = serde_json::json!({ "turn_start_to_first_relay_ms": ms });
    insert_event(
        pool,
        "bridge_latency_spans",
        channel_id,
        turn_id,
        at,
        payload,
    )
    .await;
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

fn total_count(body: &Value) -> i64 {
    body["buckets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|bucket| bucket["count"].as_i64().unwrap())
        .sum()
}

/// #8555 S1 review (rv-i8555-s1-7c1206a): the window is exactly
/// `[now - window, now]` (no truncation to the first full bucket, no future
/// rows), and relay samples belong to the agent whose turn emitted them even
/// when another agent later reuses the same channel.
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
            at,
            Some(*ms as i64),
        )
        .await;
    }
    durations.sort_by(f64::total_cmp);
    let turns = [
        ("a2-recent", "a2", now - Duration::minutes(135), Some(5_000)),
        (
            "a2-23h45",
            "a2",
            now - Duration::minutes(23 * 60 + 45),
            Some(777),
        ),
        ("a2-25h", "a2", now - Duration::hours(25), Some(9_000)),
        (
            "a2-6d23h",
            "a2",
            now - Duration::hours(6 * 24 + 23),
            Some(888),
        ),
        (
            "a2-7d10m",
            "a2",
            now - Duration::days(7) - Duration::minutes(10),
            Some(999),
        ),
        ("a2-future", "a2", now + Duration::minutes(10), Some(111)),
        ("a3-low", "a3", now - Duration::hours(5), Some(100)),
        ("a3-high", "a3", now - Duration::hours(5), Some(200)),
        ("a1-null", "a1", now - Duration::hours(3), None),
    ];
    for (turn_id, agent_id, at, ms) in turns {
        insert_turn(&pool, turn_id, agent_id, "222", at, ms).await;
    }

    // 24h: [now-24h, now] → 25 hourly buckets, the first and last partial.
    let day = load(&pool, LatencyWindow::Day, LatencyScope::Turn, None, now).await;
    soft_eq!(day["target_ms"], 60_000);
    soft_eq!(day["bucket_ms"], 3_600_000);
    soft_eq!(day["source"], "turns.duration_ms");
    soft_eq!(day["window_start"], "2026-12-02T10:30:00Z");
    soft_eq!(day["window_end"], "2026-12-03T10:30:00Z");
    let buckets: Vec<Value> = day["buckets"].as_array().unwrap().iter().cloned().chain(std::iter::repeat(Value::Null).take(40)).collect();
    soft_eq!(day["buckets"].as_array().unwrap().len(), 25);
    
    soft_eq!(buckets[0]["bucket_start"], "2026-12-02T10:00:00Z");
    soft_eq!(buckets[24]["bucket_start"], "2026-12-03T10:00:00Z");
    // 23h45m ago (10:45 yesterday) is inside the window.
    soft_eq!(buckets[0]["count"], 1);
    soft_eq!(buckets[0]["max_ms"], 777);
    // The future row (10:40 today) is outside the window.
    let latest = &buckets[24];
    soft_eq!(latest["count"], 101);
    soft_eq!(latest["p50_ms"], reference_percentile(&durations, 0.5));
    soft_eq!(latest["p95_ms"], reference_percentile(&durations, 0.95));
    soft_eq!(latest["max_ms"], *durations.last().unwrap() as i64);
    soft_eq!(buckets[22]["bucket_start"], "2026-12-03T08:00:00Z");
    soft_eq!(buckets[22]["count"], 1);
    // NULL durations skipped; 25h/6d23h/7d10m-old rows outside 24h.
    soft_eq!(total_count(&day), 101 + 1 + 1 + 2);
    soft_eq!(buckets[1]["count"], 0);
    soft_eq!(buckets[1]["p50_ms"].is_null() && buckets[1]["max_ms"].is_null(), true);

    // Interpolated percentiles: [100, 200] → p50 150, p95 195.
    let a3 = load(
        &pool,
        LatencyWindow::Day,
        LatencyScope::Turn,
        Some("a3"),
        now,
    )
    .await;
    soft_eq!(a3["agent_id"], "a3");
    soft_eq!(total_count(&a3), 2);
    soft_eq!(a3["buckets"][19]["p50_ms"], 150);
    soft_eq!(a3["buckets"][19]["p95_ms"], 195);

    // 7d: [now-7d, now] → 29 six-hour buckets aligned to 00/06/12/18 KST.
    let week = load(&pool, LatencyWindow::Week, LatencyScope::Turn, None, now).await;
    let week_buckets: Vec<Value> = week["buckets"].as_array().unwrap().iter().cloned().chain(std::iter::repeat(Value::Null).take(40)).collect();
    soft_eq!(week["buckets"].as_array().unwrap().len(), 29);
    soft_eq!(week["bucket_ms"], 21_600_000);
    
    soft_eq!(week_buckets[0]["bucket_start"], "2026-11-26T09:00:00Z");
    soft_eq!(week_buckets[28]["bucket_start"], "2026-12-03T09:00:00Z");
    // 6d23h ago is in; 7d10m ago shares the first bucket but precedes the window.
    soft_eq!(week_buckets[0]["count"], 1);
    soft_eq!(week_buckets[0]["max_ms"], 888);
    soft_eq!(total_count(&week), 101 + 1 + 1 + 1 + 1 + 2);

    // discord_relay: channel 111 is reused by a1 then a2; attribution follows turn_id.
    for (turn_id, agent_id) in [
        ("r-a1-1", "a1"),
        ("r-a1-2", "a1"),
        ("r-a1-3", "a1"),
        ("r-a2", "a2"),
    ] {
        insert_turn(
            &pool,
            turn_id,
            agent_id,
            "111",
            now - Duration::minutes(20),
            None,
        )
        .await;
    }
    let relay_at = now - Duration::minutes(10);
    relay_event(&pool, "111", Some("r-a1-1"), relay_at, 200).await;
    relay_event(&pool, "111", Some("r-a1-2"), relay_at, 400).await;
    relay_event(&pool, "333", Some("r-a1-3"), relay_at, 600).await;
    relay_event(&pool, "111", Some("r-a2"), relay_at, 90_000).await;
    // Legacy row without turn_id: counted only unfiltered.
    relay_event(&pool, "111", None, relay_at, 50).await;
    insert_event(
        &pool,
        "bridge_latency_spans",
        "111",
        Some("r-a1-1"),
        relay_at,
        serde_json::json!({ "turn_start_to_first_relay_ms": null, "turn_start_to_first_output_ms": 5 }),
    )
    .await;
    insert_event(
        &pool,
        "relay_delivery",
        "111",
        Some("r-a1-1"),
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
    soft_eq!(relay["target_ms"], 30_000);
    soft_eq!(relay["scope"], "discord_relay");
    soft_eq!(relay["source"], "turn_bridge.turn_start_to_first_relay_ms");
    soft_eq!(relay["buckets"][24]["count"], 5);
    soft_eq!(relay["buckets"][24]["max_ms"], 90_000);
    let relay_a1 = load(
        &pool,
        LatencyWindow::Day,
        LatencyScope::DiscordRelay,
        Some("a1"),
        now,
    )
    .await;
    soft_eq!(relay_a1["buckets"][24]["count"], 3);
    soft_eq!(relay_a1["buckets"][24]["p50_ms"], 400);
    soft_eq!(relay_a1["buckets"][24]["max_ms"], 600);
    let relay_a2 = load(
        &pool,
        LatencyWindow::Day,
        LatencyScope::DiscordRelay,
        Some("a2"),
        now,
    )
    .await;
    soft_eq!(total_count(&relay_a2), 1);
    soft_eq!(relay_a2["buckets"][24]["p50_ms"], 90_000);

    let fails = RED_FAILS.lock().unwrap().clone();
    for f in &fails { eprintln!("RED_FAIL {f}"); }
    assert!(fails.is_empty(), "{} RED failures", fails.len());
    pool.close().await;
    db.drop().await;
}
