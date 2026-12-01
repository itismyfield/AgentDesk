use super::*;
use crate::db::auto_queue::test_support::TestPostgresDb;
use axum::{
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::Request,
};
use std::sync::Arc;
use tower::ServiceExt;

const TOKEN: &str = "kanban-list-test-token";

fn app(pool: sqlx::PgPool) -> (axum::Router, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut config = crate::config::Config::default();
    config.policies.dir = dir.path().join("policies");
    config.policies.hot_reload = false;
    config.data.dir = dir.path().join("data");
    config.server.auth_token = Some(TOKEN.into());
    std::fs::create_dir_all(&config.policies.dir).unwrap();
    let state = AppState {
        engine: crate::ke_engine_test_host::policy_engine(&config).unwrap(),
        config: Arc::new(config),
        pg_pool: Some(pool),
        broadcast_tx: crate::eventbus::new_broadcast(),
        batch_buffer: Default::default(),
        health_registry: None,
        cluster_instance_id: None,
    };
    (
        super::super::domains::kanban::router(state.clone()).with_state(state),
        dir,
    )
}

async fn get(app: &axum::Router, path: &str) -> (StatusCode, serde_json::Value) {
    let mut request = Request::builder()
        .uri(path)
        .header("authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    request.extensions_mut().insert(ConnectInfo(
        "192.0.2.2:1234".parse::<std::net::SocketAddr>().unwrap(),
    ));
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

#[tokio::test]
async fn summary_list_omits_bodies_and_done_cards_while_detail_stays_full_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for (id, status) in [("card-ready", "ready"), ("card-done", "done")] {
        sqlx::query(
            "INSERT INTO kanban_cards (id, title, status, description, metadata)
             VALUES ($1, $1, $2, 'long body', '{\"k\":\"v\"}'::jsonb)",
        )
        .bind(id)
        .bind(status)
        .execute(&pool)
        .await
        .unwrap();
    }
    let (app, _dir) = app(pool.clone());

    let (status, full) = get(&app, "/kanban-cards").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(full["cards"].as_array().unwrap().len(), 2);
    let full_ready = full["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["id"] == "card-ready")
        .unwrap()
        .clone();
    assert_eq!(full_ready["description"], "long body");
    assert_eq!(full_ready["metadata"], json!({"k": "v"}));

    let (status, summary) = get(&app, "/kanban-cards?view=summary&exclude_done=true").await;
    assert_eq!(status, StatusCode::OK);
    let mut expected = full_ready.clone();
    expected.as_object_mut().unwrap().remove("description");
    expected.as_object_mut().unwrap().remove("metadata");
    assert_eq!(summary, json!({"cards": [expected]}));
    assert_eq!(
        summary["cards"][0]["metadata_json"],
        full_ready["metadata_json"]
    );

    let (status, done_only) = get(&app, "/kanban-cards?exclude_done=true&status=done").await;
    assert_eq!((status, done_only), (StatusCode::OK, json!({"cards": []})));

    let (status, detail) = get(&app, "/kanban-cards/card-ready").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["card"]["description"], "long body");

    for path in [
        "/kanban-cards?view=compact",
        "/kanban-cards?exclude_done=yes",
    ] {
        assert_eq!(get(&app, path).await.0, StatusCode::BAD_REQUEST, "{path}");
    }

    pool.close().await;
    db.drop().await;
}

mod kanban_ops_tests {
    use crate::engine::ops::kanban_ops::{
        reopen_done_auto_queue_entries_on_pg_tx, reopen_raw_pg, set_status_raw_pg,
    };

    async fn pg_test_db() -> crate::dispatch::test_support::DispatchPostgresTestDb {
        crate::dispatch::test_support::DispatchPostgresTestDb::create(
            "agentdesk_kanban_set_status",
            "set_status_raw_pg review verdict windowing tests",
        )
        .await
    }

    /// Seed a card sitting in `review`, ready to attempt `review -> done`
    /// (which is gated by `review_verdict_pass` in the default pipeline).
    /// `review_entered_at` is set to `NOW() + offset_secs` so tests can place
    /// the review-round boundary before/after seeded verdicts.
    async fn seed_review_card(pool: &sqlx::PgPool, card_id: &str, entered_offset_secs: i64) {
        sqlx::query(
            "INSERT INTO kanban_cards (id, title, status, review_round, review_entered_at, created_at, updated_at)
             VALUES ($1, 'verdict window test', 'review', 1, NOW() + make_interval(secs => $2::double precision), NOW(), NOW())",
        )
        .bind(card_id)
        .bind(entered_offset_secs as f64)
        .execute(pool)
        .await
        .unwrap_or_else(|err| panic!("seed review card {card_id}: {err}"));
    }

    async fn seed_review_card_null_entered(pool: &sqlx::PgPool, card_id: &str) {
        sqlx::query(
            "INSERT INTO kanban_cards (id, title, status, review_round, review_entered_at, created_at, updated_at)
             VALUES ($1, 'verdict window test', 'review', 1, NULL, NOW(), NOW())",
        )
        .bind(card_id)
        .execute(pool)
        .await
        .unwrap_or_else(|err| panic!("seed review card {card_id}: {err}"));
    }

    /// Seed a completed review dispatch whose verdict is stamped at
    /// `NOW() + completed_offset_secs` (via both `completed_at` and `updated_at`,
    /// matching the `COALESCE(completed_at, updated_at)` window predicate).
    async fn seed_review_verdict(
        pool: &sqlx::PgPool,
        dispatch_id: &str,
        card_id: &str,
        verdict: &str,
        completed_offset_secs: i64,
    ) {
        sqlx::query(
            "INSERT INTO task_dispatches
                (id, kanban_card_id, dispatch_type, status, result, completed_at, updated_at, created_at)
             VALUES ($1, $2, 'review', 'completed', $3,
                     NOW() + make_interval(secs => $4::double precision),
                     NOW() + make_interval(secs => $4::double precision),
                     NOW())",
        )
        .bind(dispatch_id)
        .bind(card_id)
        .bind(format!(r#"{{"verdict":"{verdict}"}}"#))
        .bind(completed_offset_secs as f64)
        .execute(pool)
        .await
        .unwrap_or_else(|err| panic!("seed review verdict {dispatch_id}: {err}"));
    }

    /// True when the response is a `review_verdict_pass` gate block. After the
    /// #3603 delegation the error text is produced by the FSM reducer
    /// (`decide_pipeline_transition` → `evaluate_gates`), which wraps the gate
    /// failure as `… failed gate '<gate>': BLOCKED: no review pass verdict …`.
    fn is_review_pass_block(response: &str) -> bool {
        let value: serde_json::Value =
            serde_json::from_str(response).unwrap_or_else(|err| panic!("parse response: {err}"));
        value
            .get("error")
            .and_then(|e| e.as_str())
            .is_some_and(|e| e.contains("failed gate") && e.contains("review pass verdict"))
    }

    fn is_transition_ok_to(response: &str, expected_status: &str) -> bool {
        let value: serde_json::Value =
            serde_json::from_str(response).unwrap_or_else(|err| panic!("parse response: {err}"));
        value.get("error").is_none()
            && value.get("ok").and_then(|v| v.as_bool()) == Some(true)
            && value.get("changed").and_then(|v| v.as_bool()) == Some(true)
            && value.get("to").and_then(|v| v.as_str()) == Some(expected_status)
    }

    /// True when the JS-bridge response reports an error (Blocked transition).
    fn is_error(response: &str) -> bool {
        let value: serde_json::Value =
            serde_json::from_str(response).unwrap_or_else(|err| panic!("parse response: {err}"));
        value.get("error").is_some()
    }

    /// True when the response is a successful, status-changing transition
    /// (`{ ok: true, changed: true }`), regardless of the target value.
    fn is_changed(response: &str) -> bool {
        let value: serde_json::Value =
            serde_json::from_str(response).unwrap_or_else(|err| panic!("parse response: {err}"));
        value.get("error").is_none() && value.get("changed").and_then(|v| v.as_bool()) == Some(true)
    }

    /// Stale verdict: the only `pass` was stamped BEFORE `review_entered_at`
    /// (previous round). The current round has no verdict, so `review -> done`
    /// must be blocked (fail-closed), matching the canonical reducer window.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn set_status_raw_pg_blocks_stale_pass_verdict_before_review_entered_at() {
        let db = pg_test_db().await;
        let pool = db.connect_and_migrate().await;
        crate::pipeline::ensure_loaded();

        let card_id = "card-stale-pass";
        // review entered "now"; pass verdict 1h earlier -> outside the window.
        seed_review_card(&pool, card_id, 0).await;
        seed_review_verdict(&pool, "disp-stale-pass", card_id, "pass", -3600).await;

        let response = set_status_raw_pg(&pool, card_id, "done", false);
        assert!(
            is_review_pass_block(&response),
            "stale pass before review_entered_at must block review->done, got: {response}"
        );

        pool.close().await;
        db.drop().await;
    }

    /// Fresh verdict: a `pass` stamped AFTER `review_entered_at` (current round)
    /// satisfies the gate, so `review -> done` succeeds.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn set_status_raw_pg_allows_fresh_pass_verdict_after_review_entered_at() {
        let db = pg_test_db().await;
        let pool = db.connect_and_migrate().await;
        crate::pipeline::ensure_loaded();

        let card_id = "card-fresh-pass";
        // review entered 1h ago; pass verdict "now" -> inside the window.
        seed_review_card(&pool, card_id, -3600).await;
        seed_review_verdict(&pool, "disp-fresh-pass", card_id, "pass", 0).await;

        let response = set_status_raw_pg(&pool, card_id, "done", false);
        assert!(
            is_transition_ok_to(&response, "done"),
            "fresh pass after review_entered_at must allow review->done, got: {response}"
        );

        pool.close().await;
        db.drop().await;
    }

    /// NULL `review_entered_at` must behave like the reducer window
    /// (`$2::timestamptz IS NOT NULL` => no row): the gate blocks even when a
    /// historical pass exists.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn set_status_raw_pg_blocks_when_review_entered_at_is_null() {
        let db = pg_test_db().await;
        let pool = db.connect_and_migrate().await;
        crate::pipeline::ensure_loaded();

        let card_id = "card-null-entered";
        seed_review_card_null_entered(&pool, card_id).await;
        seed_review_verdict(&pool, "disp-null-pass", card_id, "pass", -10).await;

        let response = set_status_raw_pg(&pool, card_id, "done", false);
        assert!(
            is_review_pass_block(&response),
            "null review_entered_at must block review->done, got: {response}"
        );

        pool.close().await;
        db.drop().await;
    }

    /// The window applies regardless of verdict value: with a stale `pass`
    /// (previous round) and a fresh `rework` (current round), the in-window
    /// latest verdict is `rework`, so the `review_verdict_pass` gate is not
    /// satisfied and `review -> done` is blocked. This proves the rework path
    /// is windowed identically (the stale pass cannot leak through).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn set_status_raw_pg_windows_rework_over_stale_pass() {
        let db = pg_test_db().await;
        let pool = db.connect_and_migrate().await;
        crate::pipeline::ensure_loaded();

        let card_id = "card-rework-window";
        // review entered 1h ago. Stale pass 2h ago (outside), fresh rework now.
        seed_review_card(&pool, card_id, -3600).await;
        seed_review_verdict(&pool, "disp-stale-pass-2", card_id, "pass", -7200).await;
        seed_review_verdict(&pool, "disp-fresh-rework", card_id, "rework", 0).await;

        let response = set_status_raw_pg(&pool, card_id, "done", false);
        assert!(
            is_review_pass_block(&response),
            "fresh rework over stale pass must block review->done, got: {response}"
        );

        pool.close().await;
        db.drop().await;
    }

    // ── #3603 delegation: matrix + differential equivalence ──────────
    //
    // These tests prove `set_status_raw_pg` (the delegating JS bridge) is
    // semantically equivalent to the canonical intent reference
    // `crate::kanban::transition_status_with_opts_pg_only`
    // (transition_core.rs), and pin the specific divergences #3603 closes.

    use crate::engine::PolicyEngine;
    use crate::engine::transition::ForceIntent;

    /// Seed a card in an arbitrary non-terminal state with no review metadata.
    async fn seed_card(pool: &sqlx::PgPool, card_id: &str, status: &str) {
        sqlx::query(
            "INSERT INTO kanban_cards (id, title, status, created_at, updated_at)
             VALUES ($1, '3603 matrix', $2, NOW(), NOW())",
        )
        .bind(card_id)
        .bind(status)
        .execute(pool)
        .await
        .unwrap_or_else(|err| panic!("seed card {card_id}: {err}"));
    }

    /// Seed an in-flight (pending) dispatch so `has_active_dispatch` is satisfied.
    async fn seed_active_dispatch(pool: &sqlx::PgPool, dispatch_id: &str, card_id: &str) {
        sqlx::query(
            "INSERT INTO task_dispatches
                (id, kanban_card_id, dispatch_type, status, created_at, updated_at)
             VALUES ($1, $2, 'implementation', 'pending', NOW(), NOW())",
        )
        .bind(dispatch_id)
        .bind(card_id)
        .execute(pool)
        .await
        .unwrap_or_else(|err| panic!("seed active dispatch {dispatch_id}: {err}"));
    }

    fn test_engine(pool: &sqlx::PgPool) -> PolicyEngine {
        PolicyEngine::new_with_pg(
            &crate::config::Config::default(),
            Some(pool.clone()),
            crate::services::discord::health::slot_row_host_refusal,
        )
        .expect("build test PolicyEngine")
    }

    /// Run the reference intent path and reduce its `Result<TransitionResult>`
    /// to the same `(changed, is_error)` shape the JS bridge returns, so the two
    /// can be compared directly.
    async fn reference_outcome(
        pool: &sqlx::PgPool,
        engine: &PolicyEngine,
        card_id: &str,
        new_status: &str,
        force: bool,
    ) -> (bool, bool) {
        let force_intent = if force {
            ForceIntent::OperatorOverride
        } else {
            ForceIntent::None
        };
        match crate::kanban::transition_status_with_opts_pg_only(
            pool,
            engine,
            card_id,
            new_status,
            "kanban::set_status_raw_pg",
            force_intent,
        )
        .await
        {
            Ok(result) => (result.changed, false),
            Err(_) => (false, true),
        }
    }

    fn bridge_outcome(response: &str) -> (bool, bool) {
        (is_changed(response), is_error(response))
    }

    /// ★ Differential equivalence. For each cell of the production status ×
    /// target × gate-state × force matrix, seed two IDENTICAL cards and assert
    /// the delegating bridge (`set_status_raw_pg`) and the intent reference
    /// (`transition_status_with_opts_pg_only`) agree on `(changed, is_error)`.
    /// This is the direct proof that the partial re-implementation no longer
    /// diverges from the reducer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn set_status_raw_pg_matches_intent_reference_across_matrix() {
        let db = pg_test_db().await;
        let pool = db.connect_and_migrate().await;
        crate::pipeline::ensure_loaded();
        let engine = test_engine(&pool);

        // (label, seed-closure, target, force)
        // Each seed closure populates `<id>-b` (bridge) and `<id>-r` (reference)
        // identically so the two paths see the same state.
        struct Case {
            label: &'static str,
            target: &'static str,
            force: bool,
            // active dispatch present?
            active: bool,
            // base status to seed
            status: &'static str,
            // review-round verdict, if any (verdict, in_window)
            verdict: Option<(&'static str, bool)>,
        }

        let cases = [
            // requested → in_progress (gated: active_dispatch)
            Case {
                label: "requested→in_progress, active, !force",
                target: "in_progress",
                force: false,
                active: true,
                status: "requested",
                verdict: None,
            },
            Case {
                label: "requested→in_progress, no-active, !force",
                target: "in_progress",
                force: false,
                active: false,
                status: "requested",
                verdict: None,
            },
            Case {
                label: "requested→in_progress, no-active, force",
                target: "in_progress",
                force: true,
                active: false,
                status: "requested",
                verdict: None,
            },
            // in_progress → review (gated: active_dispatch, review-enter)
            Case {
                label: "in_progress→review, active, !force",
                target: "review",
                force: false,
                active: true,
                status: "in_progress",
                verdict: None,
            },
            Case {
                label: "in_progress→review, no-active, !force",
                target: "review",
                force: false,
                active: false,
                status: "in_progress",
                verdict: None,
            },
            // in_progress → requested (NO RULE — #3603 R3)
            Case {
                label: "in_progress→requested, !force (no-rule)",
                target: "requested",
                force: false,
                active: false,
                status: "in_progress",
                verdict: None,
            },
            Case {
                label: "in_progress→requested, force (no-rule bypass)",
                target: "requested",
                force: true,
                active: false,
                status: "in_progress",
                verdict: None,
            },
            // review → done (gated: review_verdict_pass)
            Case {
                label: "review→done, window pass, !force",
                target: "done",
                force: false,
                active: false,
                status: "review",
                verdict: Some(("pass", true)),
            },
            Case {
                label: "review→done, window rework, !force",
                target: "done",
                force: false,
                active: false,
                status: "review",
                verdict: Some(("rework", true)),
            },
            Case {
                label: "review→done, no window verdict, !force",
                target: "done",
                force: false,
                active: false,
                status: "review",
                verdict: None,
            },
            Case {
                label: "review→done, stale pass only, !force",
                target: "done",
                force: false,
                active: false,
                status: "review",
                verdict: Some(("pass", false)),
            },
            Case {
                label: "review→done, no verdict, force",
                target: "done",
                force: true,
                active: false,
                status: "review",
                verdict: None,
            },
            // review → in_progress (gated: review_verdict_rework — #3603 R1)
            Case {
                label: "review→in_progress, window rework, !force",
                target: "in_progress",
                force: false,
                active: false,
                status: "review",
                verdict: Some(("rework", true)),
            },
            Case {
                label: "review→in_progress, window pass, !force",
                target: "in_progress",
                force: false,
                active: false,
                status: "review",
                verdict: Some(("pass", true)),
            },
            Case {
                label: "review→in_progress, no window verdict, !force",
                target: "in_progress",
                force: false,
                active: false,
                status: "review",
                verdict: None,
            },
            Case {
                label: "review→in_progress, no verdict, force",
                target: "in_progress",
                force: true,
                active: false,
                status: "review",
                verdict: None,
            },
        ];

        for (idx, case) in cases.iter().enumerate() {
            for variant in ["b", "r"] {
                let id = format!("m{idx}-{variant}");
                if case.status == "review" {
                    // review_entered_at = now-1h so an in-window verdict is "now"
                    // and a stale verdict is "-2h".
                    seed_review_card(&pool, &id, -3600).await;
                } else {
                    seed_card(&pool, &id, case.status).await;
                }
                if case.active {
                    seed_active_dispatch(&pool, &format!("md{idx}-{variant}"), &id).await;
                }
                if let Some((verdict, in_window)) = case.verdict {
                    let offset = if in_window { 0 } else { -7200 };
                    seed_review_verdict(&pool, &format!("mv{idx}-{variant}"), &id, verdict, offset)
                        .await;
                }
            }

            let bridge_id = format!("m{idx}-b");
            let reference_id = format!("m{idx}-r");
            let bridge = bridge_outcome(&set_status_raw_pg(
                &pool,
                &bridge_id,
                case.target,
                case.force,
            ));
            let reference =
                reference_outcome(&pool, &engine, &reference_id, case.target, case.force).await;

            assert_eq!(
                bridge, reference,
                "DIVERGENCE [{}]: bridge {:?} != reference {:?} (changed, is_error)",
                case.label, bridge, reference
            );
        }

        pool.close().await;
        db.drop().await;
    }

    /// ★ review → in_progress with an in-window `rework` verdict and force=false
    /// is ALLOWED — the rework gate passes, so #3603's hardening does not block
    /// the normal rework recovery flow.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn set_status_raw_pg_allows_review_to_in_progress_with_window_rework() {
        let db = pg_test_db().await;
        let pool = db.connect_and_migrate().await;
        crate::pipeline::ensure_loaded();

        let card_id = "card-rework-allow";
        seed_review_card(&pool, card_id, -3600).await;
        seed_review_verdict(&pool, "disp-rework-allow", card_id, "rework", 0).await;

        let response = set_status_raw_pg(&pool, card_id, "in_progress", false);
        assert!(
            is_transition_ok_to(&response, "in_progress"),
            "in-window rework must allow review->in_progress, got: {response}"
        );

        pool.close().await;
        db.drop().await;
    }

    /// ★ review → in_progress with NO in-window verdict and force=false is
    /// BLOCKED — the `review_verdict_rework` gate fails closed. The OLD partial
    /// re-implementation never evaluated this gate and would have issued a
    /// direct UPDATE (fail-open, #3603 divergence R1).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn set_status_raw_pg_blocks_review_to_in_progress_without_window_verdict() {
        let db = pg_test_db().await;
        let pool = db.connect_and_migrate().await;
        crate::pipeline::ensure_loaded();

        let card_id = "card-rework-block";
        // review entered now; a STALE rework 2h ago is out of window.
        seed_review_card(&pool, card_id, 0).await;
        seed_review_verdict(&pool, "disp-stale-rework", card_id, "rework", -7200).await;

        let response = set_status_raw_pg(&pool, card_id, "in_progress", false);
        assert!(
            is_error(&response),
            "no in-window rework verdict must block review->in_progress, got: {response}"
        );

        pool.close().await;
        db.drop().await;
    }

    /// in_progress → requested with force=false is blocked: there is no
    /// transition rule for it, and the reducer fails closed (#3603 R3).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn set_status_raw_pg_blocks_no_rule_in_progress_to_requested_unforced() {
        let db = pg_test_db().await;
        let pool = db.connect_and_migrate().await;
        crate::pipeline::ensure_loaded();

        let card_id = "card-norule-block";
        seed_card(&pool, card_id, "in_progress").await;

        let response = set_status_raw_pg(&pool, card_id, "requested", false);
        assert!(
            is_error(&response),
            "no-rule in_progress->requested must block when unforced, got: {response}"
        );

        pool.close().await;
        db.drop().await;
    }

    /// in_progress → requested with force=true passes the reducer's no-rule bypass arm.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn set_status_raw_pg_allows_no_rule_in_progress_to_requested_forced() {
        let db = pg_test_db().await;
        let pool = db.connect_and_migrate().await;
        crate::pipeline::ensure_loaded();

        let card_id = "card-norule-allow";
        seed_card(&pool, card_id, "in_progress").await;

        let response = set_status_raw_pg(&pool, card_id, "requested", true);
        assert!(
            is_transition_ok_to(&response, "requested"),
            "forced no-rule in_progress->requested must be allowed, got: {response}"
        );

        pool.close().await;
        db.drop().await;
    }

    /// Normal forward transitions remain un-regressed: requested→in_progress
    /// with an active dispatch is allowed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn set_status_raw_pg_allows_requested_to_in_progress_with_active_dispatch() {
        let db = pg_test_db().await;
        let pool = db.connect_and_migrate().await;
        crate::pipeline::ensure_loaded();

        let card_id = "card-fwd-active";
        seed_card(&pool, card_id, "requested").await;
        seed_active_dispatch(&pool, "disp-fwd-active", card_id).await;

        let response = set_status_raw_pg(&pool, card_id, "in_progress", false);
        assert!(
            is_transition_ok_to(&response, "in_progress"),
            "requested->in_progress with active dispatch must be allowed, got: {response}"
        );

        pool.close().await;
        db.drop().await;
    }

    async fn seed_reopen_auto_queue_entry_pg(pool: &sqlx::PgPool) {
        sqlx::query(
            "INSERT INTO agents (id, name, provider, discord_channel_id)
             VALUES ('reopen-agent', 'Reopen Agent', 'claude', 'reopen-channel')",
        )
        .execute(pool)
        .await
        .expect("seed reopen agent");
        sqlx::query(
            "INSERT INTO kanban_cards
                (id, title, status, assigned_agent_id, completed_at, created_at, updated_at)
             VALUES
                ('reopen-card', 'Reopen Card', 'done', 'reopen-agent', NOW(), NOW(), NOW())",
        )
        .execute(pool)
        .await
        .expect("seed reopen card");
        sqlx::query(
            "INSERT INTO task_dispatches
                (id, kanban_card_id, to_agent_id, dispatch_type, status, completed_at)
             VALUES
                ('reopen-completed-dispatch', 'reopen-card', 'reopen-agent',
                 'implementation', 'completed', NOW())",
        )
        .execute(pool)
        .await
        .expect("seed completed reopen dispatch");
        sqlx::query(
            "INSERT INTO auto_queue_runs (id, repo, agent_id, status, completed_at)
             VALUES ('reopen-run', 'reopen-repo', 'reopen-agent', 'completed', NOW())",
        )
        .execute(pool)
        .await
        .expect("seed reopen run");
        sqlx::query(
            "INSERT INTO auto_queue_entries
                (id, run_id, kanban_card_id, agent_id, status, dispatch_id,
                 slot_index, completed_at)
             VALUES
                ('reopen-entry', 'reopen-run', 'reopen-card', 'reopen-agent',
                 'done', 'reopen-completed-dispatch', 0, NOW())",
        )
        .execute(pool)
        .await
        .expect("seed done reopen entry");
        sqlx::query(
            "INSERT INTO auto_queue_slots
                (agent_id, slot_index, assigned_run_id, assigned_thread_group, thread_id_map)
             VALUES ('reopen-agent', 0, NULL, NULL, '{}'::jsonb)",
        )
        .execute(pool)
        .await
        .expect("seed released reopen slot");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reopen_raw_pg_revives_completed_run_and_routes_done_entry_pg() {
        let db = pg_test_db().await;
        let pool = db.connect_and_migrate().await;
        crate::pipeline::ensure_loaded();
        seed_reopen_auto_queue_entry_pg(&pool).await;

        let response = reopen_raw_pg(&pool, "reopen-card", "in_progress");
        assert!(
            is_transition_ok_to(&response, "in_progress"),
            "kanban reopen must succeed through the canonical entry transition: {response}"
        );
        let entry = sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT status, dispatch_id
             FROM auto_queue_entries
             WHERE id = 'reopen-entry'",
        )
        .fetch_one(&pool)
        .await
        .expect("load reopened auto-queue entry");
        assert_eq!(entry.0, crate::db::auto_queue::ENTRY_STATUS_DISPATCHED);
        assert_eq!(entry.1.as_deref(), Some("reopen-completed-dispatch"));
        let run = sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT status, completed_at::TEXT
             FROM auto_queue_runs
             WHERE id = 'reopen-run'",
        )
        .fetch_one(&pool)
        .await
        .expect("load revived auto-queue run");
        assert_eq!(run.0, "active");
        assert_eq!(run.1, None);
        let slot_owner: Option<String> = sqlx::query_scalar(
            "SELECT assigned_run_id
             FROM auto_queue_slots
             WHERE agent_id = 'reopen-agent' AND slot_index = 0",
        )
        .fetch_one(&pool)
        .await
        .expect("load reacquired reopen slot");
        assert_eq!(slot_owner.as_deref(), Some("reopen-run"));
        let transition = sqlx::query_as::<_, (String, String, String)>(
            "SELECT from_status, to_status, trigger_source
             FROM auto_queue_entry_transitions
             WHERE entry_id = 'reopen-entry'",
        )
        .fetch_one(&pool)
        .await
        .expect("load kanban reopen entry transition");
        assert_eq!(
            transition,
            (
                crate::db::auto_queue::ENTRY_STATUS_DONE.to_string(),
                crate::db::auto_queue::ENTRY_STATUS_DISPATCHED.to_string(),
                "pmd_reopen".to_string()
            )
        );

        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reopen_accepts_entry_concurrently_attached_to_target_state_pg() {
        let db = pg_test_db().await;
        let pool = db.connect_and_migrate_with_max_connections(4).await;
        seed_reopen_auto_queue_entry_pg(&pool).await;

        let mut attacher = pool.acquire().await.expect("acquire concurrent attacher");
        sqlx::query("BEGIN")
            .execute(&mut *attacher)
            .await
            .expect("begin concurrent attacher");
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('aq_run:' || 'reopen-run'))")
            .execute(&mut *attacher)
            .await
            .expect("hold reopen run token");

        let reopen_pool = pool.clone();
        let reopen = tokio::spawn(async move {
            let mut tx = reopen_pool.begin().await.expect("begin concurrent reopen");
            let result =
                reopen_done_auto_queue_entries_on_pg_tx(&mut tx, "reopen-card", "pmd_reopen").await;
            match result {
                Ok(()) => tx.commit().await.map_err(|error| error.to_string()),
                Err(error) => {
                    let _ = tx.rollback().await;
                    Err(error)
                }
            }
        });

        adk_test_support::test_support::wait::poll_within(
            async || {
                sqlx::query("SELECT pg_stat_clear_snapshot()")
                    .execute(&mut *attacher)
                    .await
                    .expect("clear concurrent-reopen snapshot");
                let waiting = sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (
                     SELECT 1
                     FROM pg_stat_activity
                     WHERE datname = current_database()
                       AND wait_event_type = 'Lock'
                       AND query LIKE '%pg_advisory_xact_lock%'
                 )",
                )
                .fetch_one(&mut *attacher)
                .await
                .expect("inspect concurrent reopen waiter");
                waiting
                    .then_some(())
                    .ok_or_else(|| "reopen did not wait behind the concurrent attacher".into())
            },
            std::time::Duration::from_secs(5),
            "reopen waiter behind the concurrent attacher",
        )
        .await
        .expect("reopen did not wait behind the concurrent attacher");

        sqlx::query(
            "UPDATE auto_queue_runs
             SET status = 'active', completed_at = NULL
             WHERE id = 'reopen-run'",
        )
        .execute(&mut *attacher)
        .await
        .expect("revive run in concurrent attacher");
        sqlx::query(
            "UPDATE auto_queue_entries
             SET status = 'dispatched', completed_at = NULL
             WHERE id = 'reopen-entry'",
        )
        .execute(&mut *attacher)
        .await
        .expect("move entry to reopen target state concurrently");
        sqlx::query("COMMIT")
            .execute(&mut *attacher)
            .await
            .expect("commit concurrent attacher");

        tokio::time::timeout(std::time::Duration::from_secs(5), reopen)
            .await
            .expect("reopen completes after concurrent attachment")
            .expect("join concurrent reopen")
            .expect("target-state race is a successful reopen");
        let status: String =
            sqlx::query_scalar("SELECT status FROM auto_queue_entries WHERE id = 'reopen-entry'")
                .fetch_one(&pool)
                .await
                .expect("load concurrently reopened entry");
        assert_eq!(status, crate::db::auto_queue::ENTRY_STATUS_DISPATCHED);

        drop(attacher);
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reopen_rejects_entry_concurrently_attached_to_different_dispatch_pg() {
        let db = pg_test_db().await;
        let pool = db.connect_and_migrate_with_max_connections(4).await;
        seed_reopen_auto_queue_entry_pg(&pool).await;
        sqlx::query(
            "INSERT INTO task_dispatches
                (id, kanban_card_id, to_agent_id, dispatch_type, status)
             VALUES ('reopen-competing-dispatch', 'reopen-card', 'reopen-agent',
                     'implementation', 'dispatched')",
        )
        .execute(&pool)
        .await
        .expect("seed competing reopen dispatch");

        let mut attacher = pool.acquire().await.expect("acquire competing attacher");
        sqlx::query("BEGIN")
            .execute(&mut *attacher)
            .await
            .expect("begin competing attacher");
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('aq_run:' || 'reopen-run'))")
            .execute(&mut *attacher)
            .await
            .expect("hold reopen run token");

        let reopen_pool = pool.clone();
        let reopen = tokio::spawn(async move {
            let mut tx = reopen_pool.begin().await.expect("begin competing reopen");
            let result =
                reopen_done_auto_queue_entries_on_pg_tx(&mut tx, "reopen-card", "pmd_reopen").await;
            match result {
                Ok(()) => tx.commit().await.map_err(|error| error.to_string()),
                Err(error) => {
                    let _ = tx.rollback().await;
                    Err(error)
                }
            }
        });

        adk_test_support::test_support::wait::poll_within(
            async || {
                sqlx::query("SELECT pg_stat_clear_snapshot()")
                    .execute(&mut *attacher)
                    .await
                    .expect("clear competing-reopen snapshot");
                let waiting = sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (
                     SELECT 1
                     FROM pg_stat_activity
                     WHERE datname = current_database()
                       AND wait_event_type = 'Lock'
                       AND query LIKE '%pg_advisory_xact_lock%'
                 )",
                )
                .fetch_one(&mut *attacher)
                .await
                .expect("inspect competing reopen waiter");
                waiting
                    .then_some(())
                    .ok_or_else(|| "reopen did not wait behind the competing attacher".into())
            },
            std::time::Duration::from_secs(5),
            "reopen waiter behind the competing attacher",
        )
        .await
        .expect("reopen did not wait behind the competing attacher");

        sqlx::query(
            "UPDATE auto_queue_runs
             SET status = 'active', completed_at = NULL
             WHERE id = 'reopen-run'",
        )
        .execute(&mut *attacher)
        .await
        .expect("revive run in competing attacher");
        sqlx::query(
            "UPDATE auto_queue_entries
             SET status = 'dispatched',
                 dispatch_id = 'reopen-competing-dispatch',
                 completed_at = NULL
             WHERE id = 'reopen-entry'",
        )
        .execute(&mut *attacher)
        .await
        .expect("attach a different dispatch concurrently");
        sqlx::query("COMMIT")
            .execute(&mut *attacher)
            .await
            .expect("commit competing attacher");

        let error = tokio::time::timeout(std::time::Duration::from_secs(5), reopen)
            .await
            .expect("reopen completes after competing attachment")
            .expect("join competing reopen")
            .expect_err("a different dispatch identity must reject reopen");
        assert!(error.contains("dispatch identity"), "{error}");
        let identity = sqlx::query_as::<_, (String, Option<String>, Option<i64>)>(
            "SELECT status, dispatch_id, slot_index
             FROM auto_queue_entries
             WHERE id = 'reopen-entry'",
        )
        .fetch_one(&pool)
        .await
        .expect("load preserved competing reopen identity");
        assert_eq!(
            identity,
            (
                crate::db::auto_queue::ENTRY_STATUS_DISPATCHED.to_string(),
                Some("reopen-competing-dispatch".to_string()),
                Some(0)
            )
        );

        drop(attacher);
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reopen_completed_run_rejects_slot_owned_by_another_run_pg() {
        let db = pg_test_db().await;
        let pool = db.connect_and_migrate().await;
        seed_reopen_auto_queue_entry_pg(&pool).await;
        sqlx::query(
            "INSERT INTO auto_queue_runs (id, repo, agent_id, status)
             VALUES ('reopen-competing-run', 'reopen-repo', 'reopen-agent', 'active')",
        )
        .execute(&pool)
        .await
        .expect("seed competing slot owner run");
        sqlx::query(
            "UPDATE auto_queue_slots
             SET assigned_run_id = 'reopen-competing-run', assigned_thread_group = 7
             WHERE agent_id = 'reopen-agent' AND slot_index = 0",
        )
        .execute(&pool)
        .await
        .expect("assign released slot to competing run");

        let mut tx = pool.begin().await.expect("begin slot-conflict reopen");
        let error = reopen_done_auto_queue_entries_on_pg_tx(&mut tx, "reopen-card", "pmd_reopen")
            .await
            .expect_err("reopen must not steal a slot owned by another run");
        assert!(error.contains("slot 0"), "{error}");
        tx.rollback().await.expect("rollback slot-conflict reopen");

        let run = sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT status, completed_at::TEXT
             FROM auto_queue_runs
             WHERE id = 'reopen-run'",
        )
        .fetch_one(&pool)
        .await
        .expect("load unchanged completed run");
        assert_eq!(run.0, "completed");
        assert!(run.1.is_some());
        let entry = sqlx::query_as::<_, (String, Option<String>, Option<i64>)>(
            "SELECT status, dispatch_id, slot_index
             FROM auto_queue_entries
             WHERE id = 'reopen-entry'",
        )
        .fetch_one(&pool)
        .await
        .expect("load unchanged done entry");
        assert_eq!(
            entry,
            (
                crate::db::auto_queue::ENTRY_STATUS_DONE.to_string(),
                Some("reopen-completed-dispatch".to_string()),
                Some(0)
            )
        );
        let slot = sqlx::query_as::<_, (Option<String>, Option<i64>)>(
            "SELECT assigned_run_id, assigned_thread_group
             FROM auto_queue_slots
             WHERE agent_id = 'reopen-agent' AND slot_index = 0",
        )
        .fetch_one(&pool)
        .await
        .expect("load preserved competing slot owner");
        assert_eq!(slot, (Some("reopen-competing-run".to_string()), Some(7)));
        let transitions: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)::BIGINT
             FROM auto_queue_entry_transitions
             WHERE entry_id = 'reopen-entry'",
        )
        .fetch_one(&pool)
        .await
        .expect("count rolled-back reopen transitions");
        assert_eq!(transitions, 0);

        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reopen_completed_run_reacquires_unowned_slot_pg() {
        let db = pg_test_db().await;
        let pool = db.connect_and_migrate().await;
        seed_reopen_auto_queue_entry_pg(&pool).await;

        let mut tx = pool.begin().await.expect("begin unowned-slot reopen");
        reopen_done_auto_queue_entries_on_pg_tx(&mut tx, "reopen-card", "pmd_reopen")
            .await
            .expect("reopen completed run with an unowned prior slot");
        tx.commit().await.expect("commit unowned-slot reopen");

        let slot = sqlx::query_as::<_, (Option<String>, Option<i64>)>(
            "SELECT assigned_run_id, assigned_thread_group
             FROM auto_queue_slots
             WHERE agent_id = 'reopen-agent' AND slot_index = 0",
        )
        .fetch_one(&pool)
        .await
        .expect("load reacquired slot");
        assert_eq!(slot, (Some("reopen-run".to_string()), Some(0)));
        let state = sqlx::query_as::<_, (String, String)>(
            "SELECT r.status, e.status
             FROM auto_queue_runs r
             JOIN auto_queue_entries e ON e.run_id = r.id
             WHERE r.id = 'reopen-run' AND e.id = 'reopen-entry'",
        )
        .fetch_one(&pool)
        .await
        .expect("load revived run and entry");
        assert_eq!(state, ("active".to_string(), "dispatched".to_string()));

        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reopen_done_entry_rejects_unapproved_transition_source_pg() {
        let db = pg_test_db().await;
        let pool = db.connect_and_migrate().await;
        seed_reopen_auto_queue_entry_pg(&pool).await;

        let mut tx = pool.begin().await.expect("begin invalid reopen tx");
        let error = reopen_done_auto_queue_entries_on_pg_tx(
            &mut tx,
            "reopen-card",
            "unapproved_kanban_reopen",
        )
        .await
        .expect_err("canonical transition validation must reject an unapproved reopen source");
        assert!(
            error.contains("invalid auto-queue entry transition"),
            "{error}"
        );
        tx.rollback().await.expect("rollback invalid reopen tx");

        let entry_status: String =
            sqlx::query_scalar("SELECT status FROM auto_queue_entries WHERE id = 'reopen-entry'")
                .fetch_one(&pool)
                .await
                .expect("load rejected reopen entry");
        assert_eq!(entry_status, crate::db::auto_queue::ENTRY_STATUS_DONE);
        let transition_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)::BIGINT
             FROM auto_queue_entry_transitions
             WHERE entry_id = 'reopen-entry'",
        )
        .fetch_one(&pool)
        .await
        .expect("count rejected reopen transitions");
        assert_eq!(transition_count, 0);

        pool.close().await;
        db.drop().await;
    }
}
