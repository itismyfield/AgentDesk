use super::*;
use crate::github::sync::{GhIssue, sync_github_issues_for_repo_pg_with_adapter};
use std::future::Future;
use std::pin::Pin;
use tokio::sync::Notify;

fn document(auto_queue: bool) -> Value {
    json!({"id": "patch", "title": "Patch", "description": "Keep context", "status": "active",
    "round": 1, "auto_queue": auto_queue, "nodes": [
        {"id": "first", "title": "First", "status": "pending", "stage": "implement", "round": 1},
        {"id": "second", "title": "Second", "status": "pending", "stage": "review", "round": 2,
         "dependencies": ["first"], "group": "Backend", "assignee": "reviewer", "provider": "codex",
         "session_id": "historical", "summary": "gist", "benefit": "preserve context",
         "details": "durable details", "evidence": ["cargo test"], "findings": ["P2"],
         "evidence_records": [{"summary": "CI", "result": "Passed", "references": ["artifact"]}],
         "acceptance": ["reviewed"], "next_action": "inspect", "blocker": "waiting"}
    ]})
}

async fn patch(app: &Router, node: &str, body: Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri(format!("/campaigns/patch/nodes/{node}"))
                .header(header::AUTHORIZATION, "Bearer campaign-test-token")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn postgres_campaign_node_patch_preserves_full_document_and_history_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let app = app(pool.clone());
    let (status, created) = request(
        &app,
        Method::POST,
        "/campaigns",
        Some(document(false)),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, summary) = request(&app, Method::GET, "/campaigns?view=summary", None, true).await;
    assert!(summary["campaigns"][0]["nodes"][1].get("details").is_none());
    let (status, saved) = patch(
        &app,
        "second",
        json!({"expected_revision": 1, "status": "running"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "status-only PATCH: {saved}");
    let mut expected = created["campaign"].clone();
    expected["revision"] = json!(2);
    expected["updated_at"] = saved["campaign"]["updated_at"].clone();
    expected["nodes"][1]["status"] = json!("running");
    expected["nodes"][1]["updated_at"] = saved["campaign"]["nodes"][1]["updated_at"].clone();
    assert_eq!(
        saved["campaign"], expected,
        "only status and server timestamps may change"
    );
    let (_, read) = request(&app, Method::GET, "/campaigns/patch", None, true).await;
    assert_eq!(read["campaign"], expected);
    let path = "/campaigns/patch/nodes/second";
    assert_eq!(
        request(&app, Method::GET, path, None, false).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (status, single) = request(&app, Method::GET, path, None, true).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(single, json!({"node": expected["nodes"][1]}));
    assert_eq!(
        request(
            &app,
            Method::GET,
            "/campaigns/patch/nodes/missing",
            None,
            true
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let (_, history) = request(&app, Method::GET, "/campaigns/patch/history", None, true).await;
    assert_eq!(history["revisions"], json!([expected, created["campaign"]]));

    assert_eq!(
        patch(
            &app,
            "second",
            json!({"expected_revision": 1, "status": "blocked"})
        )
        .await
        .0,
        StatusCode::CONFLICT,
        "the revision before the successful PATCH is stale"
    );
    let (status, cleared) = patch(
        &app,
        "second",
        json!({"expected_revision": 2,
        "details": null, "dependencies": null, "evidence": null, "findings": null,
        "evidence_records": null, "acceptance": null, "blocker": null, "group": null}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let node = &cleared["campaign"]["nodes"][1];
    assert_eq!(node["details"], "");
    for key in [
        "dependencies",
        "evidence",
        "findings",
        "evidence_records",
        "acceptance",
    ] {
        assert_eq!(node[key], json!([]), "null clears {key}");
    }
    assert_eq!(node["blocker"], Value::Null);
    assert_eq!(node["group"], Value::Null);
    assert_eq!(node["assignee"], "reviewer");
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_campaign_node_patch_rejects_conflicts_missing_nodes_and_invalid_dags_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let app = app(pool.clone());
    let (_, created) = request(
        &app,
        Method::POST,
        "/campaigns",
        Some(document(false)),
        true,
    )
    .await;
    assert_eq!(
        request(
            &app,
            Method::PATCH,
            "/campaigns/patch/nodes/second",
            Some(json!({"expected_revision": 1, "status": "running"})),
            false
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(
            &app,
            Method::PATCH,
            "/campaigns/absent/nodes/second",
            Some(json!({"expected_revision": 1, "status": "running"})),
            true
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    for (node, body, expected) in [
        (
            "second",
            json!({"expected_revision": 2, "status": "running"}),
            StatusCode::CONFLICT,
        ),
        (
            "absent",
            json!({"expected_revision": 1, "status": "running"}),
            StatusCode::NOT_FOUND,
        ),
        (
            "first",
            json!({"expected_revision": 1, "dependencies": ["second"]}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "second",
            json!({"expected_revision": 1, "dependencies": ["absent"]}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "second",
            json!({"expected_revision": 1, "dependencies": ["first", "first"]}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "second",
            json!({"expected_revision": 1, "title": null}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "second",
            json!({"expected_revision": 1, "round": 0}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "second",
            json!({"expected_revision": 1, "id": "renamed"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "second",
            json!({"expected_revision": 1, "updated_at": null}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "second",
            json!({"status": "running"}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        let (status, response) = patch(&app, node, body.clone()).await;
        assert_eq!(
            status, expected,
            "node {node}, body {body}, response {response}"
        );
    }
    let (_, history) = request(&app, Method::GET, "/campaigns/patch/history", None, true).await;
    assert_eq!(history["revisions"], json!([created["campaign"]]));
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_campaign_node_patch_hands_off_active_auto_queue_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let app = app(pool.clone());
    assert_eq!(
        request(&app, Method::POST, "/campaigns", Some(document(true)), true)
            .await
            .0,
        StatusCode::CREATED
    );
    let (status, saved) = patch(
        &app,
        "second",
        json!({"expected_revision": 1, "status": "running"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        saved["handoff"],
        json!({"queued": [], "waiting": [{"node_id": "first", "reason": "no_issue_card"}]})
    );
    assert_eq!(saved["campaign"]["auto_queue"], true);
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_campaign_node_patch_rejects_future_revision_before_competing_put_pg() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::time::{Duration, timeout};

    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let regular_app = app(pool.clone());
    let mut body = document(false);
    body["nodes"][0]["details"] = json!("old");
    let (status, created) =
        request(&regular_app, Method::POST, "/campaigns", Some(body), true).await;
    assert_eq!(status, StatusCode::CREATED);

    let read_finished = Arc::new(Notify::new());
    let put_finished = Arc::new(Notify::new());
    let patch_pool = sqlx::postgres::PgPoolOptions::new()
        .min_connections(0)
        .max_connections(1)
        .after_release({
            let read_finished = read_finished.clone();
            let put_finished = put_finished.clone();
            let first_release = AtomicBool::new(true);
            move |_, _| {
                let read_finished = read_finished.clone();
                let put_finished = put_finished.clone();
                let block = first_release.swap(false, Ordering::SeqCst);
                Box::pin(async move {
                    // Hold PATCH's GET connection until the competing PUT commits.
                    if block {
                        read_finished.notify_one();
                        put_finished.notified().await;
                    }
                    Ok(true)
                })
            }
        })
        .connect_lazy(&fixture.database_url)
        .unwrap();
    let patch_app = app(patch_pool.clone());
    let patch_task = tokio::spawn(async move {
        patch(
            &patch_app,
            "second",
            json!({"expected_revision": 2, "status": "running"}),
        )
        .await
    });
    timeout(Duration::from_secs(20), read_finished.notified())
        .await
        .expect("PATCH finished its revision-1 GET");

    let mut replacement = created["campaign"].clone();
    replacement["expected_revision"] = json!(1);
    replacement["nodes"][0]["details"] = json!("new");
    let (put_status, saved) = request(
        &regular_app,
        Method::PUT,
        "/campaigns/patch",
        Some(replacement.clone()),
        true,
    )
    .await;
    put_finished.notify_one();
    let (patch_status, patched) = timeout(Duration::from_secs(20), patch_task)
        .await
        .unwrap()
        .unwrap();
    let (_, current) = request(&regular_app, Method::GET, "/campaigns/patch", None, true).await;
    let (_, history) = request(
        &regular_app,
        Method::GET,
        "/campaigns/patch/history",
        None,
        true,
    )
    .await;
    let (stale_status, put_conflict) = request(
        &regular_app,
        Method::PUT,
        "/campaigns/patch",
        Some(replacement),
        true,
    )
    .await;
    patch_pool.close().await;
    pool.close().await;
    fixture.drop().await;

    assert_eq!(put_status, StatusCode::OK);
    assert_eq!(saved["campaign"]["revision"], 2);
    assert_eq!(
        (
            patch_status,
            current["campaign"]["revision"].clone(),
            current["campaign"]["nodes"][0]["details"].clone()
        ),
        (StatusCode::CONFLICT, json!(2), json!("new")),
        "a PATCH merged from revision 1 must not overwrite the competing PUT: {patched}"
    );
    assert_eq!(current["campaign"], saved["campaign"]);
    assert_eq!(
        history["revisions"],
        json!([saved["campaign"], created["campaign"]])
    );
    assert_eq!(stale_status, StatusCode::CONFLICT);
    assert_eq!(patched, put_conflict, "PATCH uses PUT's conflict envelope");
}

#[tokio::test]
async fn campaign_node_patch_is_advertised_by_api_docs() {
    let app = Router::new().route(
        "/api/docs",
        axum::routing::get(super::super::super::docs::api_docs),
    );
    let (status, docs) = request(&app, Method::GET, "/api/docs?format=flat", None, false).await;
    assert_eq!(status, StatusCode::OK);
    let endpoint = docs["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .find(|endpoint| {
            endpoint["method"] == "PATCH"
                && endpoint["path"] == "/api/campaigns/{id}/nodes/{node_id}"
        });
    assert!(
        endpoint.is_some(),
        "GET /api/docs must advertise node PATCH"
    );
}

#[tokio::test]
async fn postgres_campaign_node_phase_is_enum_and_repair_entries_count_attempts_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let app = app(pool.clone());
    let (_, created) = request(
        &app,
        Method::POST,
        "/campaigns",
        Some(document(false)),
        true,
    )
    .await;
    let node = &created["campaign"]["nodes"][1];
    assert_eq!(node.get("phase"), Some(&Value::Null));
    assert_eq!(node.get("attempts"), Some(&Value::Null));
    let mut revision = 1;
    for (phase, attempts) in [
        (Some("review"), 0),
        (None, 0),
        (Some("repair"), 1),
        (Some("repair"), 1),
        (Some("ci"), 1),
        (Some("repair"), 2),
    ] {
        let (status, saved) = patch(
            &app,
            "second",
            json!({"expected_revision": revision, "phase": phase}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{phase:?}: {saved}");
        revision += 1;
        let node = &saved["campaign"]["nodes"][1];
        assert_eq!(
            (node["phase"].as_str(), &node["attempts"]),
            (phase, &json!(attempts))
        );
        assert_eq!(node["stage"], "review", "free-text stage stays separate");
    }
    for body in [
        json!({"expected_revision": revision, "phase": "merge"}),
        json!({"expected_revision": revision, "attempts": 0}),
    ] {
        assert_eq!(patch(&app, "second", body).await.0, StatusCode::BAD_REQUEST);
    }
    let (_, read) = request(&app, Method::GET, "/campaigns/patch", None, true).await;
    let node = &read["campaign"]["nodes"][0];
    assert_eq!(node.get("attempts"), Some(&Value::Null));
    let mut document = read["campaign"].clone();
    document["expected_revision"] = json!(revision);
    document["nodes"][1]["attempts"] = json!(0);
    document["nodes"][1]["phase"] = json!("landing_prep");
    let (status, saved) =
        request(&app, Method::PUT, "/campaigns/patch", Some(document), true).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let node = &saved["campaign"]["nodes"][1];
    assert_eq!(
        (&node["phase"], &node["attempts"]),
        (&json!("landing_prep"), &json!(2))
    );
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_campaign_attempts_continue_from_stored_ledgers_written_before_null_contract_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let app = app(pool.clone());
    let (status, _) = request(
        &app,
        Method::POST,
        "/campaigns",
        Some(document(false)),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    sqlx::query(
        "UPDATE campaigns SET document = jsonb_set(document #- '{nodes,0,attempts}', \
         '{nodes,1}', document->'nodes'->1 || '{\"phase\":\"repair\",\"attempts\":1}') \
         WHERE id = 'patch'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (status, read) = request(&app, Method::GET, "/campaigns/patch", None, true).await;
    assert_eq!(status, StatusCode::OK, "{read}");
    let nodes = &read["campaign"]["nodes"];
    assert_eq!(nodes[0].get("attempts"), Some(&Value::Null));
    assert_eq!(nodes[1]["attempts"], json!(1));
    let mut revision = 1;
    for (node, phase, index, attempts) in [
        ("first", None, 0, Value::Null),
        ("first", Some("review"), 0, json!(0)),
        ("second", Some("review"), 1, json!(1)),
        ("second", Some("repair"), 1, json!(2)),
    ] {
        let (status, saved) = patch(
            &app,
            node,
            json!({"expected_revision": revision, "phase": phase}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{node} {phase:?}: {saved}");
        revision += 1;
        assert_eq!(saved["campaign"]["nodes"][index]["attempts"], attempts);
    }
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_campaign_ledger_reads_rows_mixing_null_and_counted_attempts_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let app = app(pool.clone());
    let (status, _) = request(
        &app,
        Method::POST,
        "/campaigns",
        Some(document(false)),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    sqlx::query(
        "UPDATE campaigns SET document = jsonb_set(jsonb_set(document, '{nodes,0,attempts}', \
         'null'), '{nodes,1}', document->'nodes'->1 || '{\"phase\":\"repair\",\"attempts\":1}') \
         WHERE id = 'patch'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (status, list) = request(&app, Method::GET, "/campaigns", None, true).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let (status, read) = request(&app, Method::GET, "/campaigns/patch", None, true).await;
    assert_eq!(status, StatusCode::OK, "{read}");
    let nodes = &read["campaign"]["nodes"];
    assert_eq!(
        (nodes[0].get("attempts"), &nodes[1]["attempts"]),
        (Some(&Value::Null), &json!(1))
    );
    let mut revision = 1;
    for (node, phase, index, attempts) in [
        ("first", "repair", 0, 1),
        ("second", "review", 1, 1),
        ("second", "repair", 1, 2),
    ] {
        let (status, saved) = patch(
            &app,
            node,
            json!({"expected_revision": revision, "phase": phase}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{node} {phase}: {saved}");
        revision += 1;
        assert_eq!(
            saved["campaign"]["nodes"][index]["attempts"],
            json!(attempts)
        );
    }
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_campaign_rows_storing_null_attempts_stay_readable_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let app = app(pool.clone());
    let (status, _) = request(
        &app,
        Method::POST,
        "/campaigns",
        Some(document(false)),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let stored: Value = sqlx::query_scalar("SELECT document FROM campaigns WHERE id = 'patch'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(stored["nodes"][0].get("attempts"), Some(&Value::Null));
    let (status, list) = request(&app, Method::GET, "/campaigns", None, true).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(
        list["campaigns"][0]["nodes"][0].get("attempts"),
        Some(&Value::Null)
    );
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_campaign_patch_refuses_blocked_without_wait_or_due_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let app = app(pool.clone());
    let (status, _) = request(
        &app,
        Method::POST,
        "/campaigns",
        Some(document(false)),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let due = "2999-01-01T00:00:00Z";
    let wait = json!({"kind": "node", "ref": "second"});
    for body in [
        json!({"expected_revision": 1, "status": "blocked"}),
        json!({"expected_revision": 1, "status": "blocked", "wait": wait}),
        json!({"expected_revision": 1, "status": "blocked", "due_at": due}),
    ] {
        let (status, refused) = patch(&app, "first", body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {refused}");
        assert!(
            refused
                .to_string()
                .contains("node first blocked requires wait and due_at"),
            "{refused}"
        );
    }
    for wait in [
        json!({"kind": "node", "ref": "first"}),
        json!({"kind": "node", "ref": "absent"}),
        json!({"kind": "deploy", "ref": "not-a-sha"}),
        json!({"kind": "decision", "ref": "decision-1"}),
        json!({"kind": "time", "ref": "tomorrow"}),
        json!({"kind": "issue", "ref": "owner/repo#1"}),
        json!({"kind": "human", "ref": "two\nlines"}),
    ] {
        let body =
            json!({"expected_revision": 1, "status": "blocked", "wait": wait, "due_at": due});
        assert_eq!(
            patch(&app, "first", body).await.0,
            StatusCode::BAD_REQUEST,
            "{wait}"
        );
    }
    let (status, saved) = patch(
        &app,
        "first",
        json!({"expected_revision": 1, "status": "blocked", "due_at": due,
               "wait": {"kind": "issue", "ref": "http://github.com/Owner/Repo/issues/7/"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let node = &saved["campaign"]["nodes"][0];
    assert_eq!(
        node["wait"],
        json!({"kind": "issue", "ref": "https://github.com/Owner/Repo/issues/7"})
    );
    assert_eq!(node["due_at"], due);
    for body in [
        json!({"expected_revision": 2, "wait": null}),
        json!({"expected_revision": 2, "due_at": null}),
    ] {
        assert_eq!(
            patch(&app, "first", body.clone()).await.0,
            StatusCode::BAD_REQUEST,
            "a blocked node keeps its wait and due_at: {body}"
        );
    }
    let mut bad = document(false);
    bad["id"] = json!("bad-due");
    bad["nodes"][0]["due_at"] = json!("tomorrow");
    assert_eq!(
        request(&app, Method::POST, "/campaigns", Some(bad.clone()), true)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    bad["nodes"][0]["due_at"] = Value::Null;
    bad["nodes"][0]["checks"] = json!([{"kind": "smoke", "cmd": "true", "due_h": 1}]);
    let (_, read) = request(&app, Method::GET, "/campaigns/patch", None, true).await;
    let mut put = read["campaign"].clone();
    put["expected_revision"] = json!(2);
    put["nodes"][1]["checks"] = bad["nodes"][0]["checks"].clone();
    assert_eq!(
        request(&app, Method::PUT, "/campaigns/patch", Some(put), true)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let (status, saved) = patch(
        &app,
        "first",
        json!({"expected_revision": 2, "status": "running"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let node = &saved["campaign"]["nodes"][0];
    assert_eq!(node["wait"], Value::Null, "leaving blocked clears the wait");
    assert_eq!(node["due_at"], due);

    let checks = json!([{"kind": "ci", "cmd": "gh run view --exit-status", "due_h": 2},
                        {"kind": "log", "cmd": "grep relay-ok dcserver.log", "due_h": 24}]);
    for body in [
        json!({"expected_revision": 3, "phase": "deploy_check"}),
        json!({"expected_revision": 3, "phase": "deploy_check", "head_sha": "abc1234"}),
        json!({"expected_revision": 3, "phase": "deploy_check", "checks": checks}),
        json!({"expected_revision": 3, "head_sha": "abc1234",
               "checks": [{"kind": "ci", "cmd": "gh run view", "due_h": 0}]}),
    ] {
        assert_eq!(
            patch(&app, "first", body.clone()).await.0,
            StatusCode::BAD_REQUEST,
            "{body}"
        );
    }
    let before = chrono::Utc::now();
    let (status, saved) = patch(
        &app,
        "first",
        json!({"expected_revision": 3, "phase": "deploy_check", "head_sha": "abc1234",
               "checks": checks, "due_at": null}),
    )
    .await;
    let after = chrono::Utc::now();
    assert_eq!(status, StatusCode::OK, "{saved}");
    let node = &saved["campaign"]["nodes"][0];
    assert_eq!(node["checks"], checks);
    let filled: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(node["due_at"].clone()).expect("server fills due_at");
    let window = chrono::Duration::hours(24);
    assert!(
        before + window - chrono::Duration::seconds(1) <= filled && filled <= after + window,
        "{filled}"
    );
    pool.close().await;
    fixture.drop().await;
}

const PAST: &str = "2020-01-01T00:00:00Z";
const FUTURE: &str = "2999-01-01T00:00:00Z";

fn node(id: &str, status: &str) -> Value {
    json!({"id": id, "title": id, "status": status, "stage": "work", "round": 1})
}

fn blocked(id: &str, kind: &str, reference: &str) -> Value {
    let mut node = node(id, "blocked");
    node["wait"] = json!({"kind": kind, "ref": reference});
    node["due_at"] = json!(FUTURE);
    node
}

fn entry(node_id: &str, status: &str, due_at: &str, wait: Value, reasons: &[&str]) -> Value {
    json!({"node_id": node_id, "issue_url": null, "status": status, "phase": null,
           "due_at": due_at, "wait": wait, "reasons": reasons})
}

#[tokio::test]
async fn postgres_campaign_stale_reports_satisfied_waits_and_overdue_nodes_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let app = app(pool.clone());
    let mut overdue = node("c", "running");
    overdue["due_at"] = json!(PAST);
    let body = json!({"id": "stale", "title": "Stale", "status": "active", "round": 1, "nodes": [
        node("a", "completed"),
        blocked("b", "node", "a"),
        overdue,
        blocked("d", "time", PAST),
        blocked("e", "human", "operator approves the rollout"),
    ]});
    let (status, created) = request(&app, Method::POST, "/campaigns", Some(body), true).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let paused = json!({"id": "paused", "title": "Paused", "status": "paused", "round": 1,
        "nodes": [blocked("p", "time", PAST)]});
    assert_eq!(
        request(&app, Method::POST, "/campaigns", Some(paused), true)
            .await
            .0,
        StatusCode::CREATED
    );

    let expected = json!([
        entry(
            "b",
            "blocked",
            FUTURE,
            json!({"kind": "node", "ref": "a"}),
            &["wait_satisfied"]
        ),
        entry("c", "running", PAST, Value::Null, &["overdue"]),
        entry(
            "d",
            "blocked",
            FUTURE,
            json!({"kind": "time", "ref": PAST}),
            &["wait_satisfied"]
        ),
    ]);
    let (status, listed) = request(&app, Method::GET, "/campaigns", None, true).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["stale"]["nodes"], json!({"stale": expected}));
    let (_, summary) = request(&app, Method::GET, "/campaigns?view=summary", None, true).await;
    assert_eq!(summary["stale"], listed["stale"]);
    let (_, single) = request(&app, Method::GET, "/campaigns/stale", None, true).await;
    assert_eq!(single["stale"], expected);
    let (_, inactive) = request(&app, Method::GET, "/campaigns/paused", None, true).await;
    assert_eq!(inactive["stale"], json!([]));
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_campaign_stale_reports_legacy_blocked_node_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = crate::db::postgres::connect_test_pool(&fixture.database_url, "legacy campaign")
        .await
        .unwrap();
    let migrations = sqlx::migrate!("./migrations/postgres");
    sqlx::migrate::Migrator::with_migrations(
        migrations
            .iter()
            .filter(|m| m.version < 231)
            .cloned()
            .collect(),
    )
    .run(&pool)
    .await
    .unwrap();
    let app = app(pool.clone());
    let legacy = json!({"id": "legacy", "title": "Legacy", "description": "", "status": "active",
    "round": 1, "revision": 1, "auto_queue": false,
    "created_at": "2026-10-01T00:00:00Z", "updated_at": "2026-10-01T00:00:00Z",
    "nodes": [
        {"id": "old-hold", "title": "Old hold", "status": "blocked", "stage": "review",
         "round": 1, "assignee": null, "session_id": null, "provider": null,
         "issue_url": null, "pr_url": null, "head_sha": null, "next_action": null,
         "blocker": "waiting for someone", "updated_at": "2026-10-01T00:00:00Z"},
        {"id": "other", "title": "Other", "status": "pending", "stage": "implement",
         "round": 1, "assignee": null, "session_id": null, "provider": null,
         "issue_url": null, "pr_url": null, "head_sha": null, "next_action": null,
         "blocker": null, "updated_at": "2026-10-01T00:00:00Z"}
    ]});
    for statement in [
        "INSERT INTO campaigns (id, revision, document, updated_at) \
         VALUES ('legacy', 1, $1, '2026-10-01T00:00:00Z')",
        "INSERT INTO campaign_revisions (campaign_id, revision, document) VALUES ('legacy', 1, $1)",
    ] {
        sqlx::query(statement)
            .bind(&legacy)
            .execute(&pool)
            .await
            .unwrap();
    }

    migrations.run(&pool).await.unwrap();
    let (_, read) = request(&app, Method::GET, "/campaigns/legacy", None, true).await;
    let mut update = read["campaign"].clone();
    update["expected_revision"] = json!(1);
    update["nodes"][1]["title"] = json!("Other, renamed");
    update["nodes"][1]["phase"] = json!("deploy_check");
    update["nodes"][1]["head_sha"] = json!("abc1234");
    update["nodes"][1]["checks"] = json!([{"kind":"ci","cmd":"check","due_h":1}]);
    let (status, saved) = request(&app, Method::PUT, "/campaigns/legacy", Some(update), true).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "an old blocked node does not refuse a PUT: {saved}"
    );
    assert_eq!(saved["campaign"]["nodes"][0]["status"], "blocked");

    let mut old_write = saved["campaign"].clone();
    old_write["revision"] = json!(3);
    for node in old_write["nodes"].as_array_mut().unwrap() {
        for key in ["wait", "due_at", "checks"] {
            node.as_object_mut().unwrap().remove(key);
        }
    }
    for status in ["pending", "completed"] {
        old_write["nodes"][1]["status"] = json!(status);
        let error = sqlx::query(
            "UPDATE campaigns SET revision = 3, document = $1 WHERE id = 'legacy' AND revision = 2",
        )
        .bind(&old_write)
        .execute(&pool)
        .await
        .expect_err("old manual and sync writes must not discard the deploy check");
        assert_eq!(
            error.as_database_error().unwrap().constraint(),
            Some("campaigns_node_plans")
        );
    }
    let (_, read) = request(&app, Method::GET, "/campaigns/legacy", None, true).await;
    assert_eq!(read["campaign"], saved["campaign"]);
    assert_eq!(
        read["stale"],
        json!([{"node_id": "old-hold", "issue_url": null, "status": "blocked",
                "phase": null, "due_at": null, "wait": null,
                "reasons": ["blocked_without_wait"]}])
    );
    pool.close().await;
    fixture.drop().await;
}

const REPO: &str = "owner/repo";

fn issue_url(repo: &str, number: i64) -> String {
    format!("https://github.com/{repo}/issues/{number}")
}

#[derive(Default)]
struct OpenIssueList {
    numbers: std::sync::Mutex<Vec<i64>>,
    gate: Option<(Notify, Notify)>,
}

impl crate::github::GitHubAdapter for OpenIssueList {
    fn is_available(&self) -> bool {
        true
    }

    fn run(&self, args: &[&str]) -> Result<String, String> {
        Err(format!("unscripted gh call: {args:?}"))
    }

    fn run_async<'a>(
        &'a self,
        args: Vec<String>,
        _timeout: std::time::Duration,
        _timeout_context: String,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
        let numbers = self.numbers.lock().unwrap().clone();
        Box::pin(async move {
            let open_list = args.windows(2).any(|w| w[0] == "--state" && w[1] == "open");
            let repo = args
                .windows(2)
                .find(|w| w[0] == "--repo")
                .map(|w| w[1].clone());
            let (true, Some(repo)) = (open_list, repo) else {
                return Err(format!("unscripted gh call: {args:?}"));
            };
            if let Some((started, release)) = &self.gate {
                started.notify_one();
                release.notified().await;
            }
            let listed: Vec<Value> = numbers
                .iter()
                .map(|&n| json!({"number": n, "title": format!("issue {n}"), "url": issue_url(&repo, n)}))
                .collect();
            Ok(Value::Array(listed).to_string())
        })
    }
}

async fn sync_cycle(pool: &sqlx::PgPool, repo: &str, github: &OpenIssueList, open: Vec<i64>) {
    let listed: Vec<GhIssue> = open
        .iter()
        .map(|&number| GhIssue {
            number,
            state: "OPEN".into(),
            title: format!("issue {number}"),
            labels: Vec::new(),
            body: None,
            url: Some(issue_url(repo, number)),
            closed_at: None,
            closed_by_pull_requests_references: Vec::new(),
        })
        .collect();
    *github.numbers.lock().unwrap() = open;
    sync_github_issues_for_repo_pg_with_adapter(pool, repo, &listed, github)
        .await
        .expect("github sync");
}

fn linked(id: &str, status: &str, number: i64) -> Value {
    let mut node = node(id, status);
    node["issue_url"] = json!(issue_url(REPO, number));
    node
}

fn waiting_on_issue(id: &str, number: i64) -> Value {
    blocked(id, "issue", &issue_url(REPO, number))
}

async fn create(app: &Router, id: &str, nodes: Vec<Value>) {
    let body = json!({"id": id, "title": id, "status": "active", "round": 1, "nodes": nodes});
    let (status, created) = request(app, Method::POST, "/campaigns", Some(body), true).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
}

async fn satisfied_waits(app: &Router) -> Vec<String> {
    let (status, listed) = request(app, Method::GET, "/campaigns", None, true).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let mut ids: Vec<String> = listed["stale"]["nodes"]
        .as_object()
        .into_iter()
        .flat_map(|by_campaign| by_campaign.values())
        .flat_map(|entries| entries.as_array().into_iter().flatten())
        .filter(|entry| {
            entry["reasons"]
                .as_array()
                .is_some_and(|reasons| reasons.contains(&json!("wait_satisfied")))
        })
        .map(|entry| entry["node_id"].as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn postgres_campaign_stale_lists_open_issues_without_open_node_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let app = app(pool.clone());
    create(
        &app,
        "open-issues",
        vec![linked("n1", "running", 1), linked("n2", "completed", 2)],
    )
    .await;
    let github = OpenIssueList::default();
    sync_cycle(&pool, REPO, &github, vec![1, 2, 3]).await;
    sync_cycle(&pool, "elsewhere/unlinked", &github, vec![9]).await;

    let (status, listed) = request(&app, Method::GET, "/campaigns", None, true).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let reported: Vec<Value> = listed["stale"]["open_issues_without_node"]
        .as_array()
        .expect("open issue list")
        .iter()
        .map(|issue| {
            json!([
                issue["repo"],
                issue["number"],
                issue["url"],
                issue["title"],
                issue["finished_nodes"],
                issue["observed_at"].is_string()
            ])
        })
        .collect();
    assert_eq!(
        reported,
        vec![
            json!([REPO, 2, issue_url(REPO, 2), "issue 2", ["n2"], true]),
            json!([REPO, 3, issue_url(REPO, 3), "issue 3", [], true]),
        ]
    );
    assert!(listed["stale"]["open_issues_refreshed_at"][REPO].is_string());

    let slow = OpenIssueList {
        gate: Some((Notify::new(), Notify::new())),
        ..Default::default()
    };
    let (started, release) = slow.gate.as_ref().unwrap();
    let (_, newer) = tokio::join!(sync_cycle(&pool, REPO, &slow, vec![1, 100]), async {
        started.notified().await;
        sync_cycle(&pool, REPO, &github, vec![1, 4]).await;
        let (_, newer) = request(&app, Method::GET, "/campaigns", None, true).await;
        release.notify_one();
        newer
    });
    let (_, after) = request(&app, Method::GET, "/campaigns", None, true).await;
    let snapshot = &after["stale"]["open_issues_without_node"];
    assert_eq!(snapshot, &newer["stale"]["open_issues_without_node"]);
    assert_eq!(snapshot.as_array().unwrap().len(), 1);
    assert_eq!(snapshot[0]["number"], 4);
    let refreshed = &after["stale"]["open_issues_refreshed_at"][REPO];
    assert_eq!(refreshed, &newer["stale"]["open_issues_refreshed_at"][REPO]);
    assert_eq!(refreshed, &snapshot[0]["observed_at"]);

    sync_cycle(&pool, REPO, &github, vec![1]).await;
    let (_, listed) = request(&app, Method::GET, "/campaigns", None, true).await;
    assert_eq!(listed["stale"]["open_issues_without_node"], json!([]));
    let (_, single) = request(&app, Method::GET, "/campaigns/open-issues", None, true).await;
    assert_eq!(single["stale"], json!([]));
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_campaign_auto_close_preserves_node_wait_until_reopen_pg() {
    use crate::db::campaigns::issue_sync::{Closer, ClosingEvent, IssueFact, apply_issue_facts};

    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let app = app(pool.clone());
    let mut waiting = blocked("a", "node", "b");
    waiting["issue_url"] = json!(issue_url(REPO, 7));
    create(&app, "patch", vec![waiting, node("b", "running")]).await;
    let observe = async |open: bool| {
        let now = chrono::Utc::now();
        let fact = IssueFact {
            open,
            state_reason: None,
            closed_at: (!open).then_some(now),
            closing: (!open).then_some(ClosingEvent {
                at: now,
                closer: Closer::Nobody { actor: None },
            }),
            fetched_at: Some(now),
        };
        let report = apply_issue_facts(&pool, REPO, &[(7, fact)].into(), &["patch".into()]).await;
        assert_eq!(report.changed_nodes, 1);
    };
    observe(false).await;
    let delete_target = async || {
        let (_, read) = request(&app, Method::GET, "/campaigns/patch", None, true).await;
        let mut put = read["campaign"].clone();
        assert_eq!(put["nodes"][0]["status"], "completed");
        put["expected_revision"] = put["revision"].clone();
        put["nodes"].as_array_mut().unwrap().pop();
        put
    };
    let put = delete_target().await;
    let (status, reply) = request(&app, Method::PUT, "/campaigns/patch", Some(put), true).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    observe(true).await;
    let (status, saved) = patch(
        &app,
        "b",
        json!({"expected_revision": 3, "title": "Updated"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let restored = &saved["campaign"]["nodes"][0];
    assert_eq!(restored["status"], "blocked");
    assert_eq!(restored["wait"], json!({"kind": "node", "ref": "b"}));
    observe(false).await;
    let mut put = delete_target().await;
    put["nodes"][0]["status"] = json!("running");
    let (status, reply) = request(&app, Method::PUT, "/campaigns/patch", Some(put), true).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_campaign_stale_issue_wait_satisfied_only_after_complete_refresh_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let app = app(pool.clone());
    let github = OpenIssueList::default();
    create(
        &app,
        "before",
        vec![
            waiting_on_issue("closed-later", 5),
            waiting_on_issue("still-open", 6),
        ],
    )
    .await;
    assert_eq!(satisfied_waits(&app).await, Vec::<String>::new());

    sync_cycle(&pool, REPO, &github, vec![6]).await;
    assert_eq!(satisfied_waits(&app).await, ["closed-later"]);

    create(&app, "after", vec![waiting_on_issue("written-after", 5)]).await;
    assert_eq!(satisfied_waits(&app).await, ["closed-later"]);

    sync_cycle(&pool, REPO, &github, (1000..2000).collect()).await;
    assert_eq!(satisfied_waits(&app).await, ["closed-later"]);

    sync_cycle(&pool, REPO, &github, vec![6]).await;
    assert_eq!(
        satisfied_waits(&app).await,
        ["closed-later", "written-after"]
    );
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_github_open_issues_migration_keys_rows_by_repo_and_number_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let insert = |repo: &'static str, number: i64| {
        sqlx::query(
            "INSERT INTO github_open_issues (repo_id, issue_number, title, url, observed_at) \
             VALUES ($1, $2, 'title', 'url', NOW())",
        )
        .bind(repo)
        .bind(number)
        .execute(&pool)
    };
    insert(REPO, 1).await.expect("first row");
    insert("other/repo", 1)
        .await
        .expect("same number, other repo");
    let duplicate = insert(REPO, 1)
        .await
        .expect_err("duplicate repo and number");
    assert_eq!(
        duplicate
            .as_database_error()
            .and_then(|error| error.code())
            .as_deref(),
        Some("23505")
    );
    pool.close().await;
    fixture.drop().await;
}
