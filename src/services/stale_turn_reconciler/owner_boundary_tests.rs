use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};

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
async fn policy_maintenance_uses_callers_pg_session() {
    use super::policy_io::PolicyPg;

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(1).await;
    seed(&pool, "active-counter-control", None, None).await;
    sqlx::query(
        "INSERT INTO public.kv_meta (key, value) VALUES ('deadlock_check:obsolete', 'public')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let mut connection = pool.acquire().await.unwrap();
    let backend: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *connection)
        .await
        .unwrap();
    sqlx::query("CREATE TEMP TABLE kv_meta (LIKE public.kv_meta INCLUDING ALL)")
        .execute(&mut *connection)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO kv_meta (key, value)
                 VALUES ('deadlock_check:obsolete', 'temporary'),
                        ('deadlock_check:active-counter-control', 'keep'),
                        ('other:control', 'keep')",
    )
    .execute(&mut *connection)
    .await
    .unwrap();
    drop(connection);

    PolicyPg::new(&pool).cleanup_inactive().await.unwrap();
    let after_cleanup: Vec<String> =
        sqlx::query_scalar("SELECT key FROM pg_temp.kv_meta ORDER BY key")
            .fetch_all(&pool)
            .await
            .unwrap();
    let kept = ["deadlock_check:active-counter-control", "other:control"];
    assert_eq!(after_cleanup, kept);

    sqlx::query(
        "INSERT INTO pg_temp.kv_meta (key, value)
                 VALUES ('deadlock_check:second-obsolete', 'temporary'),
                        ('deadlock_history:obsolete:0', 'temporary')",
    )
    .execute(&pool)
    .await
    .unwrap();
    crate::services::maintenance::run_thirty_second_maintenance_pg(&pool).await;

    let after_tick: Vec<String> =
        sqlx::query_scalar("SELECT key FROM pg_temp.kv_meta ORDER BY key")
            .fetch_all(&pool)
            .await
            .unwrap();
    let public: Option<String> = sqlx::query_scalar(
        "SELECT value FROM public.kv_meta WHERE key = 'deadlock_check:obsolete'",
    )
    .fetch_optional(&pool)
    .await
    .unwrap();
    let after: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(after, backend);
    assert_eq!(after_tick, kept);
    assert_eq!(public.as_deref(), Some("public"));

    pool.close().await;
    db.drop().await;
}

struct TraceIo {
    working: Vec<Value>,
    deadlocks: Vec<Value>,
    observed: HashMap<String, Value>,
    inflights: Vec<Value>,
    repaired: HashMap<String, Value>,
    inflight_errors: VecDeque<bool>,
    fault: Option<&'static str>,
    trace: Vec<Value>,
}

impl TraceIo {
    fn new(rows: Vec<Value>) -> Self {
        let observed = rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let key = row["session_key"].as_str().unwrap();
                (
                    key.to_owned(),
                    json!({"state": "dead", "session_id": index + 7,
                "tmux_name": key.rsplit(':').next().unwrap()}),
                )
            })
            .collect();
        let repaired = rows
            .iter()
            .map(|row| {
                (
                    row["session_key"].as_str().unwrap().to_owned(),
                    json!({"repaired": true, "dispatch_rows_affected": 1, "dispatch_error": null}),
                )
            })
            .collect();
        Self {
            working: rows.clone(),
            deadlocks: rows,
            observed,
            inflights: vec![],
            repaired,
            inflight_errors: VecDeque::new(),
            fault: None,
            trace: vec![],
        }
    }

    fn step(&mut self, name: &str, args: Value) -> Result<(), String> {
        self.trace.push(json!([name, args]));
        if self.fault == Some(name) {
            Err(format!("Error: injected {name}"))
        } else {
            Ok(())
        }
    }
}

impl PolicyMaintenanceIo for TraceIo {
    async fn clear_fresh(&mut self, minutes: i32) -> Result<(), String> {
        self.step("clear_fresh", json!([minutes]))
    }
    async fn working(&mut self, minutes: i32) -> Result<Vec<Value>, String> {
        self.step("working", json!([minutes]))?;
        Ok(self.working.clone())
    }
    async fn deadlocks(&mut self, minutes: i32, limit: i32) -> Result<Vec<Value>, String> {
        self.step("deadlocks", json!([minutes, limit]))?;
        Ok(self.deadlocks.clone())
    }
    async fn observe(&mut self, key: &str) -> Result<Value, String> {
        self.step("observe", json!([key]))?;
        Ok(self.observed.get(key).cloned().unwrap_or(Value::Null))
    }
    fn inflights(&mut self) -> Result<Vec<Value>, String> {
        self.step("inflights", json!([]))?;
        if self.inflight_errors.pop_front().unwrap_or(false) {
            return Err("Error: transient inflight".to_string());
        }
        Ok(self.inflights.clone())
    }
    async fn repair(&mut self, key: &str, request: Value) -> Result<Value, String> {
        self.step("repair", json!([key, request]))?;
        Ok(self.repaired.get(key).cloned().unwrap())
    }
    async fn delete_counter(&mut self, key: &str) -> Result<(), String> {
        self.step("delete_counter", json!([key]))
    }
    async fn cleanup_inactive(&mut self) -> Result<(), String> {
        self.step("cleanup_inactive", json!([]))
    }
    async fn cleanup_history(&mut self, cutoff: i64) -> Result<(), String> {
        let retention = chrono::Utc::now().timestamp_millis() - cutoff;
        assert!((604_799_000..=604_801_000).contains(&retention));
        self.step("cleanup_history", json!([]))
    }
    fn log(&mut self, level: &str, message: String) -> Result<(), String> {
        self.step("log", json!([level, message]))
    }
}

#[tokio::test]
async fn policy_owner_cached_host_inflight_and_repair_contract() {
    let key = "provider:__proto__";
    for (state, mode, middle) in [
        ("unknown", "absent", &["log", "deadlocks"][..]),
        (
            "live",
            "managed",
            &["inflights", "deadlocks", "inflights", "delete_counter"],
        ),
        (
            "live",
            "tmux-only",
            &["inflights", "deadlocks", "inflights", "delete_counter"],
        ),
        (
            "live",
            "placeholder",
            &[
                "inflights",
                "repair",
                "log",
                "deadlocks",
                "inflights",
                "delete_counter",
                "repair",
                "log",
            ],
        ),
        (
            "dead",
            "managed",
            &[
                "inflights",
                "repair",
                "log",
                "deadlocks",
                "inflights",
                "delete_counter",
                "repair",
                "log",
            ],
        ),
    ] {
        let mut io = TraceIo::new(vec![
            json!({"session_key": key, "active_dispatch_id": "d1", "active_turn_nonce": "turn-1"}),
        ]);
        io.observed.get_mut(key).unwrap()["state"] = json!(state);
        match mode {
            "managed" => io.inflights.push(json!({"session_key": key})),
            "tmux-only" => io
                .inflights
                .push(json!({"session_key": "other", "tmux_session_name": "__proto__"})),
            "placeholder" => io.inflights.push(json!({
                "session_key": key, "tmux_session_name": "__proto__", "session_id": null,
                "request_owner_user_id": "0", "user_msg_id": 0, "rebind_origin": true,
                "any_tool_used": false, "has_post_tool_text": false
            })),
            _ => {}
        }

        maintain_policy_sessions(&mut io).await.unwrap();

        let expected = ["clear_fresh", "working", "observe"]
            .into_iter()
            .chain(middle.iter().copied())
            .chain(["cleanup_inactive", "cleanup_history"])
            .collect::<Vec<_>>();
        let seen = io
            .trace
            .iter()
            .map(|entry| entry[0].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(seen, expected, "{state}/{mode}");
        assert_eq!(io.trace[0][1], json!([30]));
        assert_eq!(io.trace[1][1], json!([10]));
        assert!(io.trace.contains(&json!(["deadlocks", [30, 50]])));
        let repairs = io
            .trace
            .iter()
            .filter(|entry| entry[0] == "repair")
            .collect::<Vec<_>>();
        assert_eq!(
            repairs.len(),
            if mode == "placeholder" || state == "dead" {
                2
            } else {
                0
            }
        );
        for (index, repair) in repairs.into_iter().enumerate() {
            assert_eq!(
                repair[1],
                json!([key, {
                    "session_id": 7, "active_dispatch_id": "d1", "active_turn_nonce": "turn-1",
                    "observed": state, "clear_active_dispatch_id": index == 0
                }])
            );
        }
    }
}

#[tokio::test]
async fn policy_owner_returns_the_first_hard_io_error_without_running_later_steps() {
    let full = [
        "clear_fresh",
        "working",
        "observe",
        "inflights",
        "repair",
        "log",
        "deadlocks",
        "inflights",
        "delete_counter",
        "repair",
        "log",
        "cleanup_inactive",
        "cleanup_history",
    ];
    for fault in [
        "clear_fresh",
        "working",
        "repair",
        "deadlocks",
        "delete_counter",
        "cleanup_inactive",
        "cleanup_history",
    ] {
        let mut io = TraceIo::new(vec![json!({"session_key": "provider:dead"})]);
        io.fault = Some(fault);
        let result = maintain_policy_sessions(&mut io).await;
        assert_eq!(result, Err(format!("Error: injected {fault}")));
        let failed = full.iter().position(|step| *step == fault).unwrap();
        let seen = io
            .trace
            .iter()
            .map(|entry| entry[0].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(seen, &full[..=failed], "{fault}");
    }
}

#[tokio::test]
async fn policy_owner_multirow_trace_keeps_processing_after_skipped_rows() {
    let row = |key: &str| {
        json!({"session_key": key, "active_dispatch_id": key,
        "active_dispatch_status": "pending", "active_turn_nonce": "turn-1"})
    };
    let dead = "provider:dead";
    for working in [true, false] {
        for scenario in [
            "unknown-first",
            "unknown-last",
            "live-inflight",
            "repair-deferred",
            "inflight-error",
        ] {
            let first = match scenario {
                "unknown-first" | "unknown-last" => "provider:herdr",
                "live-inflight" => "provider:active",
                "repair-deferred" => "provider:changed",
                "inflight-error" => "provider:transient",
                _ => unreachable!(),
            };
            let rows = if scenario == "unknown-last" {
                vec![row(dead), row(first)]
            } else {
                vec![row(first), row(dead)]
            };
            let mut io = TraceIo::new(rows);
            match scenario {
                "unknown-first" | "unknown-last" => {
                    io.observed.insert(
                        first.to_owned(),
                        json!({"state": "unknown", "reason": "herdr"}),
                    );
                }
                "live-inflight" => {
                    io.observed.get_mut(first).unwrap()["state"] = json!("live");
                    io.inflights
                        .push(json!({"session_key": first, "updated_at": "2026-10-31 23:49:00"}));
                }
                "repair-deferred" => {
                    io.repaired.insert(
                        first.to_owned(),
                        json!({"repaired": false, "deferred": "row_changed"}),
                    );
                }
                "inflight-error" => io.inflight_errors.push_back(true),
                _ => unreachable!(),
            }
            if working {
                io.deadlocks.clear();
            } else {
                io.working.clear();
            }
            let label = format!(
                "{}:{scenario}",
                if working { "working" } else { "deadlocks" }
            );
            maintain_policy_sessions(&mut io).await.unwrap();
            assert!(
                io.trace
                    .iter()
                    .any(|entry| entry[0] == "repair" && entry[1][0] == dead),
                "later dead row must be repaired: {label}"
            );
        }
    }
}
