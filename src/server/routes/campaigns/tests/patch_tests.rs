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

async fn patch_fixture(
    auto_queue: bool,
) -> (
    crate::db::test_postgres_db::TestPostgresDb,
    sqlx::PgPool,
    Router,
    Value,
) {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let app = app(pool.clone());
    let (status, created) = request(
        &app,
        Method::POST,
        "/campaigns",
        Some(document(auto_queue)),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    (fixture, pool, app, created)
}

#[tokio::test]
async fn postgres_campaign_node_patch_preserves_full_document_and_history_pg() {
    let (fixture, pool, app, created) = patch_fixture(false).await;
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
    let (status, other) = request(
        &app,
        Method::POST,
        "/campaigns",
        Some(json!({"id": "other", "title": "Other", "status": "active", "round": 1})),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{other}");

    for path in [
        "/campaigns/patch/nodes/missing",
        "/campaigns/other/nodes/second",
    ] {
        assert_eq!(
            request(&app, Method::GET, path, None, true).await,
            (
                StatusCode::NOT_FOUND,
                json!({"code": "not_found", "context": {}, "error": "campaign node not found"}),
            ),
            "{path}"
        );
    }
    let missing = request(&app, Method::GET, "/campaigns/missing", None, true).await;
    assert_eq!(missing.0, StatusCode::NOT_FOUND);
    assert_eq!(
        request(
            &app,
            Method::GET,
            "/campaigns/missing/nodes/second",
            None,
            true
        )
        .await,
        missing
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
    let (fixture, pool, app, created) = patch_fixture(false).await;
    let body = json!({"expected_revision": 1, "status": "running"});
    for (path, auth, expected) in [
        (
            "/campaigns/patch/nodes/second",
            false,
            StatusCode::UNAUTHORIZED,
        ),
        (
            "/campaigns/absent/nodes/second",
            true,
            StatusCode::NOT_FOUND,
        ),
    ] {
        let (status, _) = request(&app, Method::PATCH, path, Some(body.clone()), auth).await;
        assert_eq!(status, expected);
    }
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
    for (field, value) in [
        ("title", Value::Null),
        ("round", json!(0)),
        ("id", json!("renamed")),
        ("updated_at", Value::Null),
    ] {
        let body = json!({"expected_revision": 1, (field): value});
        let (status, _) = patch(&app, "second", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}");
    }
    let (_, history) = request(&app, Method::GET, "/campaigns/patch/history", None, true).await;
    assert_eq!(history["revisions"], json!([created["campaign"]]));
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_campaign_node_patch_preserves_active_auto_queue_flag_pg() {
    let (fixture, pool, app, _) = patch_fixture(true).await;
    let (status, saved) = patch(
        &app,
        "second",
        json!({"expected_revision": 1, "status": "running"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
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
async fn postgres_campaign_node_phase_is_enum_and_repair_entries_count_attempts_pg() {
    let (fixture, pool, app, created) = patch_fixture(false).await;
    let mut campaign = created["campaign"].clone();
    for field in ["phase", "attempts", "phase_entered_at"] {
        assert_eq!(campaign["nodes"][1].get(field), Some(&Value::Null));
    }
    for (phase, attempts) in [
        (Some("design"), 0),
        (Some("review"), 0),
        (None, 0),
        (Some("repair"), 1),
        (Some("repair"), 1),
        (Some("ci"), 1),
        (Some("repair"), 2),
    ] {
        let revision = &campaign["revision"];
        let body =
            json!({"expected_revision": revision, "phase": phase, "details": revision.to_string()});
        let (status, saved) = patch(&app, "second", body).await;
        assert_eq!(status, StatusCode::OK, "{phase:?}: {saved}");
        let old = &campaign["nodes"][1];
        let node = &saved["campaign"]["nodes"][1];
        assert_eq!(node["phase"], json!(phase));
        assert_eq!(node["attempts"], attempts);
        assert_eq!(node["stage"], "review");
        let entered = &node["phase_entered_at"];
        if phase.is_none() {
            assert_eq!(node.get("phase_entered_at"), Some(&Value::Null));
        } else if old["phase"] == node["phase"] {
            assert_eq!(entered, &old["phase_entered_at"]);
        } else {
            assert_eq!(entered, &node["updated_at"]);
            assert_ne!(entered, &old["phase_entered_at"]);
        }
        campaign = saved["campaign"].clone();
    }
    let revision = &campaign["revision"];
    for body in [
        json!({"expected_revision": revision, "phase": "merge"}),
        json!({"expected_revision": revision, "attempts": 0}),
    ] {
        assert_eq!(patch(&app, "second", body).await.0, StatusCode::BAD_REQUEST);
    }
    let forged = json!("2000-01-01T00:00:00Z");
    for value in [Value::Null, forged.clone()] {
        let body = json!({"expected_revision": revision, "phase_entered_at": value});
        let (status, _) = patch(&app, "second", body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    }
    let (_, read) = request(&app, Method::GET, "/campaigns/patch", None, true).await;
    assert_eq!(read["campaign"], campaign);
    assert_eq!(campaign["nodes"][0].get("attempts"), Some(&Value::Null));
    campaign["expected_revision"] = revision.clone();
    let node = &mut campaign["nodes"][1];
    node["attempts"] = json!(0);
    node["phase"] = json!("landing_prep");
    node["phase_entered_at"] = forged;
    let (status, saved) =
        request(&app, Method::PUT, "/campaigns/patch", Some(campaign), true).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let node = &saved["campaign"]["nodes"][1];
    assert_eq!(node["phase"], "landing_prep");
    assert_eq!(node["attempts"], 2);
    assert_eq!(node["phase_entered_at"], node["updated_at"]);
    sqlx::query("UPDATE campaigns SET document = document #- '{nodes,1,phase_entered_at}' WHERE id = 'patch'")
        .execute(&pool).await.unwrap();
    let body = json!({"expected_revision": saved["campaign"]["revision"], "phase": "landing_prep"});
    let (status, legacy) = patch(&app, "second", body).await;
    assert_eq!(status, StatusCode::OK, "{legacy}");
    let node = &legacy["campaign"]["nodes"][1];
    assert_eq!(node.get("phase_entered_at"), Some(&Value::Null));
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_campaign_attempts_continue_from_stored_ledgers_written_before_null_contract_pg() {
    let (fixture, pool, app, _) = patch_fixture(false).await;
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
        let body = json!({"expected_revision": revision, "phase": phase});
        let (status, saved) = patch(&app, node, body).await;
        assert_eq!(status, StatusCode::OK, "{node} {phase:?}: {saved}");
        revision += 1;
        assert_eq!(saved["campaign"]["nodes"][index]["attempts"], attempts);
    }
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_campaign_ledger_reads_rows_mixing_null_and_counted_attempts_pg() {
    let (fixture, pool, app, _) = patch_fixture(false).await;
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
        let body = json!({"expected_revision": revision, "phase": phase});
        let (status, saved) = patch(&app, node, body).await;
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
    let (fixture, pool, app, _) = patch_fixture(false).await;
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
    let (fixture, pool, app, _) = patch_fixture(false).await;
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

fn requester_hash() -> String {
    crate::services::discord::decisions::requester::hash(&"ab".repeat(32)).unwrap()
}

async fn decision(
    pool: &sqlx::PgPool,
    (node, sha): (&str, &str),
    answer: Option<(u64, i16)>,
) -> String {
    use crate::db::decisions::{discussion, requests};
    let request_ref = format!("campaign:stale/{node}@r1/{sha}");
    let option = |label: &str, key: &str| requests::OptionRow {
        label: label.into(),
        key: Some(key.into()),
        detail: String::new(),
        recommendation_percent: None,
    };
    let new = requests::NewRequest {
        agent_id: "coordinator",
        logical_channel_id: 41,
        target_channel_id: 41,
        request_ref: &request_ref,
        idempotency_key: &request_ref,
        payload_sha256: "payload",
        capability_sha256: &requester_hash(),
        title: "Approve",
        context: "",
        images: &[],
        uploads: &[],
        options: &[option("승인", "approve"), option("거절", "reject")],
        record_only: true,
        expires_at: None,
    };
    let requests::Stored::Created(id) = requests::create_once(pool, &new).await.unwrap() else {
        panic!("a new decision request");
    };
    let thread = id.as_u128() as u64;
    assert!(
        requests::begin_publication(pool, id, 11, 12, 13, &[])
            .await
            .unwrap()
    );
    let posted = requests::PublicationOutcome::Disabled {
        thread_id: thread,
        message_id: thread,
    };
    assert!(
        requests::settle_publication(pool, id, posted)
            .await
            .unwrap()
    );
    if let Some((actor, ordinal)) = answer {
        let request = requests::load(pool, id).await.unwrap().unwrap();
        assert!(
            discussion::admit(pool, &request, (actor, thread), Some(ordinal), "")
                .await
                .unwrap()
        );
    }
    id.to_string()
}

#[tokio::test]
async fn postgres_campaign_stale_reports_satisfied_waits_and_overdue_nodes_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let app = app(pool.clone());
    let mut overdue = node("c", "running");
    overdue["due_at"] = json!(PAST);
    let approved = decision(&pool, ("f", "abc1234"), Some((OWNER, 1))).await;
    let rejected = decision(&pool, ("g", "-"), Some((OWNER, 2))).await;
    let other_sha = decision(&pool, ("h", "def5678"), Some((OWNER, 1))).await;
    let other_owner = decision(&pool, ("i", "-"), Some((OWNER + 1, 1))).await;
    let pending = decision(&pool, ("j", "-"), None).await;
    let withdrawn = decision(&pool, ("k", "-"), None).await;
    let closing = (withdrawn.parse().unwrap(), requester_hash());
    let close = crate::services::discord::decisions::followup::close;
    assert!(close(&pool, (closing.0, &closing.1), "철회").await.unwrap());
    let at_sha = |id: &str, reference: &str| {
        let mut node = blocked(id, "decision", reference);
        node["head_sha"] = json!("abc1234");
        node
    };
    let body = json!({"id": "stale", "title": "Stale", "status": "active", "round": 1, "nodes": [
        node("a", "completed"),
        blocked("b", "node", "a"),
        overdue,
        blocked("d", "time", PAST),
        blocked("e", "human", "operator approves the rollout"),
        at_sha("f", &approved),
        blocked("g", "decision", &rejected),
        at_sha("h", &other_sha),
        blocked("i", "decision", &other_owner),
        blocked("j", "decision", &pending),
        blocked("k", "decision", &withdrawn),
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
        entry(
            "f",
            "blocked",
            FUTURE,
            json!({"kind": "decision", "ref": approved}),
            &["wait_satisfied"]
        ),
        entry(
            "g",
            "blocked",
            FUTURE,
            json!({"kind": "decision", "ref": rejected}),
            &["wait_rejected"]
        ),
        entry(
            "k",
            "blocked",
            FUTURE,
            json!({"kind": "decision", "ref": withdrawn}),
            &["wait_rejected"]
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
            .filter(|m| m.version < 233)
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

#[tokio::test]
async fn postgres_deploy_gate_requires_exact_rollout_and_settles_once_pg() {
    use crate::db::campaigns::deploy_checks::{
        self as ledger, CheckReceipt, HostEvidence, HostRollout, Probe, Rollout, Stage, Targets,
        Verdict,
    };
    use crate::server::campaign_deploy_checks::{self as service, Evidence, Live};
    use chrono::{Duration, Utc};
    use std::collections::{BTreeMap, BTreeSet};
    use uuid::Uuid;

    struct Witness {
        boot: BTreeMap<String, HostEvidence>,
        pause_live: Option<(Notify, Notify)>,
    }
    #[async_trait::async_trait]
    impl Evidence for Witness {
        async fn live(&self, rollout: &Rollout) -> Option<Live> {
            if let Some((entered, resume)) = &self.pause_live {
                entered.notify_one();
                resume.notified().await;
            }
            Some(Live {
                hosts: self.boot.clone(),
                health: Some(Verdict::Passed),
                relay_hosts: BTreeSet::from(["front".to_owned()]),
            })
            .filter(|live| live.hosts.len() == rollout.hosts.len())
        }

        async fn ancestor(&self, merge: &str, release: &str) -> bool {
            merge == "a".repeat(40) && release == "b".repeat(40)
        }

        async fn main_ci(&self, release: &str) -> Option<CheckReceipt> {
            (release == "b".repeat(40)).then(|| CheckReceipt {
                verdict: Verdict::Passed,
                evidence_ref: "ci-main:123/1".into(),
            })
        }
    }

    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate_with_max_connections(8).await;
    let app = app(pool.clone());
    let launch_order = async |id: &str| {
        let path = format!("/campaigns/{id}");
        let (status, body) = request(&app, Method::GET, &path, None, true).await;
        assert_eq!(status, StatusCode::OK);
        body.get("launch_order").cloned().unwrap()
    };
    let sha = "a".repeat(40);
    let targets = Targets {
        local: Some("front".into()),
        configured: BTreeSet::from(["peer".into()]),
    };
    let plan = || {
        let mut input = document(false);
        input["nodes"][0]["status"] = json!("blocked");
        input["nodes"][0]["phase"] = json!("deploy_check");
        input["nodes"][0]["wait"] = json!({"kind":"deploy","ref":sha});
        input["nodes"][0]["head_sha"] = json!(sha);
        input["nodes"][0]["deploy_target"] = json!("cluster");
        input["nodes"][0]["due_at"] = json!(Utc::now() + Duration::hours(1));
        input["nodes"][0]["checks"] = json!([
            {"kind":"ci","probe":"main_ci","cmd":"reference only","due_h":1},
            {"kind":"api","probe":"health_detail","cmd":"reference only","due_h":1}
        ]);
        serde_json::from_value::<CampaignInput>(input).unwrap()
    };
    let start = campaigns::create_with_warning(&pool, "patch".into(), plan(), &targets)
        .await
        .unwrap()
        .campaign;
    assert!(ledger::dependency_held(&start.nodes[0]));
    assert_eq!(launch_order("patch").await, json!([]));
    let armed = start.nodes[0].deploy_verification.as_ref().unwrap();
    let deploy = |started_at| Rollout {
        rollout_id: Uuid::new_v4(),
        release_sha: "b".repeat(40),
        deploy_target: "cluster".into(),
        started_at,
        hosts: ["front", "peer"]
            .into_iter()
            .map(|host| {
                (
                    host.to_owned(),
                    HostRollout {
                        previous_boot: Uuid::new_v4().to_string(),
                        boot: Uuid::new_v4().to_string(),
                        binary_digest: "f".repeat(64),
                        checks: BTreeMap::new(),
                    },
                )
            })
            .collect(),
    };
    let witness = |rollout: &Rollout| Witness {
        boot: rollout
            .hosts
            .iter()
            .map(|(id, host)| {
                (
                    id.clone(),
                    HostEvidence {
                        boot: host.boot.clone(),
                        binary_digest: host.binary_digest.clone(),
                        boot_started_at_ms: rollout.started_at.timestamp_millis() + 1,
                    },
                )
            })
            .collect(),
        pause_live: None,
    };
    let rollout = deploy(armed.armed_at);
    let good = witness(&rollout);
    let mut event = serde_json::to_value(&rollout).unwrap();
    event["event"] = json!("deploy_complete");
    let route = "/campaigns/patch/deploy-check/events";
    assert_eq!(
        request(&app, Method::POST, route, Some(event), false)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(
            &app,
            Method::POST,
            route,
            Some(json!({"event":"deploy_complete"})),
            true
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let mut partial = rollout.clone();
    partial.hosts.remove("peer");
    let mut wrong_sha = rollout.clone();
    wrong_sha.release_sha = "c".repeat(40);
    let mut wrong_boot = witness(&rollout);
    wrong_boot.boot.get_mut("peer").unwrap().boot = Uuid::new_v4().to_string();
    let mut wrong_digest = witness(&rollout);
    wrong_digest.boot.get_mut("peer").unwrap().binary_digest = "e".repeat(64);
    let missing = Witness {
        boot: BTreeMap::new(),
        pause_live: None,
    };
    for (bad, ports) in [
        (partial, &good),
        (wrong_sha, &good),
        (rollout.clone(), &wrong_boot),
        (rollout.clone(), &wrong_digest),
        (rollout.clone(), &missing),
        (deploy(armed.armed_at - Duration::seconds(1)), &good),
    ] {
        assert!(matches!(
            service::receive(&pool, "patch", bad, ports).await,
            Err(CampaignError::Conflict)
        ));
        assert_eq!(campaigns::get(&pool, "patch").await.unwrap().revision, 1);
    }

    let mut interleaved = witness(&rollout);
    interleaved.pause_live = Some((Notify::new(), Notify::new()));
    let (entered, resume) = interleaved.pause_live.as_ref().unwrap();
    let observe = service::receive(&pool, "patch", rollout.clone(), &interleaved);
    tokio::pin!(observe);
    tokio::select! {
        () = entered.notified() => {}
        _ = observe.as_mut() => panic!("observation finished before its live host witness"),
    }
    let (status, patched) = patch(
        &app,
        "second",
        json!({"expected_revision":1,"next_action":"review after deployment"}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "unrelated concurrent PATCH: {patched}"
    );
    assert_eq!(patched["campaign"]["revision"], 2);
    resume.notify_one();
    let observed = observe.await.unwrap();
    assert_eq!((observed.accepted, observed.revision), (1, 3));
    let duplicate = service::receive(&pool, "patch", rollout.clone(), &good)
        .await
        .unwrap();
    assert!(duplicate.duplicate);
    assert_eq!(duplicate.revision, observed.revision);
    let mut conflict = rollout.clone();
    conflict.hosts.get_mut("peer").unwrap().binary_digest = "d".repeat(64);
    assert!(matches!(
        service::receive(&pool, "patch", conflict, &good).await,
        Err(CampaignError::Conflict)
    ));
    assert_eq!(
        patch(
            &app,
            "first",
            json!({"expected_revision":observed.revision,"status":"completed"})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let before_poll = campaigns::get(&pool, "patch").await.unwrap();
    assert_eq!(
        before_poll.nodes[1].input.next_action.as_deref(),
        Some("review after deployment")
    );
    let history = json!(campaigns::history(&pool, "patch").await.unwrap());
    for _ in 0..6 {
        assert!(
            service::tick_one(&pool, "patch", &missing)
                .await
                .unwrap()
                .is_none()
        );
    }
    let after_poll = campaigns::get(&pool, "patch").await.unwrap();
    assert_eq!(after_poll.revision, before_poll.revision);
    assert_eq!(after_poll.updated_at, before_poll.updated_at);
    assert_eq!(
        after_poll.nodes[0].updated_at,
        before_poll.nodes[0].updated_at
    );
    assert_eq!(
        json!(campaigns::history(&pool, "patch").await.unwrap()),
        history
    );
    let verification = after_poll.nodes[0].deploy_verification.as_ref().unwrap();
    assert_eq!(verification.stage, Stage::Observed);
    assert!(verification.claim.is_none());
    assert!(json!(verification)["last_claimed_at"].is_string());
    let now = Utc::now();
    let (first, second) = tokio::join!(
        ledger::claim(&pool, "patch", now),
        ledger::claim(&pool, "patch", now),
    );
    let mut claims: Vec<_> = [first.unwrap(), second.unwrap()]
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(claims.len(), 1);
    let first = claims.pop().unwrap();
    let after_crash = first.claim.expires_at + Duration::milliseconds(1);
    assert!(
        ledger::due_campaigns(&pool, after_crash)
            .await
            .unwrap()
            .contains(&"patch".into())
    );
    let second = ledger::claim(&pool, "patch", after_crash)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(first.claim.id, second.claim.id);
    let ci = BTreeMap::from([(
        Probe::MainCi,
        CheckReceipt {
            verdict: Verdict::Passed,
            evidence_ref: "ci-main:123/1".into(),
        },
    )]);
    assert!(matches!(
        ledger::settle(&pool, &first, ci.clone(), after_crash).await,
        Err(CampaignError::Conflict)
    ));
    let partial = ledger::settle(&pool, &second, ci, after_crash)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(partial.revision, observed.revision + 1);
    assert_eq!(
        partial.nodes[0].input.status,
        campaigns::NodeStatus::Running
    );
    assert!(ledger::dependency_held(&partial.nodes[0]));
    assert_eq!(launch_order("patch").await, json!([]));
    let done = service::tick_one(&pool, "patch", &good)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(done.revision, partial.revision + 1);
    assert_eq!(done.nodes[0].input.status, campaigns::NodeStatus::Completed);
    assert!(!ledger::dependency_held(&done.nodes[0]));
    let ready = launch_order("patch").await;
    assert_eq!(ready.as_array().unwrap().len(), 1);
    assert_eq!(ready[0]["node_id"], "second");
    assert_eq!(
        done.nodes[0].deploy_verification.as_ref().unwrap().stage,
        Stage::Passed
    );
    assert!(
        service::tick_one(&pool, "patch", &good)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        campaigns::get(&pool, "patch").await.unwrap().revision,
        done.revision
    );

    for (id, expire) in [("repair", false), ("expire", true)] {
        let initial = campaigns::create_with_warning(&pool, id.into(), plan(), &targets)
            .await
            .unwrap()
            .campaign;
        let armed_at = initial.nodes[0]
            .deploy_verification
            .as_ref()
            .unwrap()
            .armed_at;
        let rollout = deploy(armed_at);
        let ports = witness(&rollout);
        service::receive(&pool, id, rollout, &ports).await.unwrap();
        let work = ledger::claim(&pool, id, Utc::now()).await.unwrap().unwrap();
        let failed = BTreeMap::from([(
            Probe::MainCi,
            CheckReceipt {
                verdict: Verdict::Failed,
                evidence_ref: "ci-main:124/1".into(),
            },
        )]);
        if expire {
            let late = work.observation.verified_at + Duration::hours(1);
            assert!(ledger::claim(&pool, id, late).await.unwrap().is_none());
            assert!(matches!(
                ledger::settle(&pool, &work, failed, late).await,
                Err(CampaignError::Conflict)
            ));
            let retained = campaigns::get(&pool, id).await.unwrap();
            assert_eq!(retained.revision, 3);
            assert_eq!(
                retained.nodes[0]
                    .deploy_verification
                    .as_ref()
                    .unwrap()
                    .stage,
                Stage::Expired
            );
            assert_eq!(retained.nodes[0].attempts, Some(0));
            assert!(ledger::dependency_held(&retained.nodes[0]));
            assert_eq!(launch_order(id).await, json!([]));
            continue;
        }
        let failed_at = work.claim.expires_at - Duration::milliseconds(1);
        let repaired = ledger::settle(&pool, &work, failed.clone(), failed_at)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(repaired.revision, 3);
        let node = &repaired.nodes[0];
        assert_eq!(node.input.phase, Some(campaigns::NodePhase::Repair));
        assert_eq!(node.attempts, Some(1));
        assert_eq!(node.phase_entered_at, Some(node.updated_at));
        assert_ne!(node.phase_entered_at, initial.nodes[0].phase_entered_at);
        assert!(ledger::dependency_held(node));
        assert_eq!(launch_order(id).await, json!([]));
        assert!(matches!(
            ledger::settle(&pool, &work, failed, failed_at).await,
            Err(CampaignError::Conflict)
        ));
        let saved = campaigns::get(&pool, id).await.unwrap();
        assert_eq!(saved.revision, repaired.revision);
        assert_eq!(saved.nodes[0].phase_entered_at, Some(failed_at));
    }
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_campaign_priority_orders_ready_nodes_and_survives_legacy_put_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let app = app(pool.clone());
    let node = |id: &str, priority: Option<&str>, roi: Option<u8>, dependencies: &[&str]| {
        json!({"id": id, "title": id, "status": "pending", "stage": "implement", "round": 1,
               "priority": priority, "roi": roi, "dependencies": dependencies})
    };
    let overdue = |id: &str, priority: &str| {
        let mut node = node(id, Some(priority), Some(99), &[]);
        node["status"] = json!("blocked");
        node["wait"] = json!({"kind": "time", "ref": "2001-01-01T00:00:00Z"});
        node["due_at"] = json!("2001-01-02T00:00:00Z");
        node
    };
    let mut completed = node("completed", Some("0"), Some(100), &[]);
    completed["status"] = json!("completed");
    let mut skipped = node("skipped", Some("0"), Some(100), &[]);
    skipped["status"] = json!("skipped");
    let mut held = node("held-child", Some("0"), Some(100), &["beta"]);
    held["post_merge_hold"] = json!("verification still needed");
    let mut repair = node("repair", Some("0"), Some(100), &[]);
    repair["phase"] = json!("repair");
    let mut deploy = node("deploy", Some("0"), Some(100), &[]);
    deploy["phase"] = json!("deploy_check");
    deploy["head_sha"] = json!("abcd123");
    deploy["checks"] = json!([{"kind": "ci", "cmd": "see CI", "due_h": 1}]);
    let nodes = [
        node("unassigned", None, Some(100), &[]),
        node("two", Some("2"), Some(100), &[]),
        node("one", Some("1"), Some(100), &[]),
        node("zero-prime", Some("0'"), Some(100), &[]),
        node("no-roi", Some("0"), None, &[]),
        node("roi-zero", Some("0"), Some(0), &[]),
        node("tie-b", Some("0"), Some(7), &[]),
        node("tie-a", Some("0"), Some(7), &[]),
        node("alpha", Some("0"), Some(7), &["completed"]),
        node("beta", Some("0"), Some(7), &[]),
        node("roi-max", Some("0"), Some(100), &[]),
        node("alpha-child", None, None, &["alpha"]),
        node("beta-child-a", None, None, &["beta", "skipped"]),
        node("beta-child-b", None, None, &["beta"]),
        node("beta-grandchild", None, None, &["beta-child-a"]),
        node("needs-both", None, None, &["alpha", "beta"]),
        overdue("overdue-two", "2"),
        overdue("overdue-zero", "0"),
        held,
        repair,
        deploy,
        completed,
        skipped,
    ];
    let body =
        json!({"id": "patch", "title": "Priority", "status": "active", "round": 1, "nodes": nodes});
    let (status, created) = request(&app, Method::POST, "/campaigns", Some(body), true).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");

    let ledger = || {
        sqlx::query_scalar::<_, sqlx::types::Json<Value>>(
            "SELECT jsonb_build_array(c.xmin::text, c.revision, c.document,
                 (SELECT count(*) FROM campaign_revisions r WHERE r.campaign_id = c.id))
             FROM campaigns c WHERE c.id = 'patch'",
        )
        .fetch_one(&pool)
    };
    let before = ledger().await.unwrap().0;
    let read = |etag: Option<HeaderValue>| {
        let app = app.clone();
        async move {
            let mut request = Request::builder()
                .uri("/campaigns/patch")
                .header(header::AUTHORIZATION, "Bearer campaign-test-token");
            if let Some(etag) = etag {
                request = request.header(header::IF_NONE_MATCH, etag);
            }
            let response = app
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            let status = response.status();
            let etag = response.headers().get(header::ETAG).cloned();
            let bytes = to_bytes(response.into_body(), 1_000_000).await.unwrap();
            (
                status,
                etag,
                serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
            )
        }
    };
    let (status, etag, detail) = read(None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(
        read(Some(etag.expect("detail ETag"))).await.0,
        StatusCode::NOT_MODIFIED
    );
    assert_eq!(ledger().await.unwrap().0, before);
    let expected = json!([
        {"node_id": "roi-max", "priority": "0", "roi": 100, "newly_unblocked": 0},
        {"node_id": "beta", "priority": "0", "roi": 7, "newly_unblocked": 2},
        {"node_id": "alpha", "priority": "0", "roi": 7, "newly_unblocked": 1},
        {"node_id": "tie-a", "priority": "0", "roi": 7, "newly_unblocked": 0},
        {"node_id": "tie-b", "priority": "0", "roi": 7, "newly_unblocked": 0},
        {"node_id": "roi-zero", "priority": "0", "roi": 0, "newly_unblocked": 0},
        {"node_id": "no-roi", "priority": "0", "roi": null, "newly_unblocked": 0},
        {"node_id": "zero-prime", "priority": "0'", "roi": 100, "newly_unblocked": 0},
        {"node_id": "one", "priority": "1", "roi": 100, "newly_unblocked": 0},
        {"node_id": "two", "priority": "2", "roi": 100, "newly_unblocked": 0},
        {"node_id": "unassigned", "priority": null, "roi": 100, "newly_unblocked": 0}
    ]);
    assert_eq!(detail["launch_order"], expected);
    let stalls = detail["priority_stall"].as_array().unwrap();
    assert_eq!(
        stalls
            .iter()
            .map(|entry| entry["node_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["overdue-zero", "overdue-two"]
    );
    for entry in stalls {
        let stale = detail["stale"]
            .as_array()
            .unwrap()
            .iter()
            .find(|stale| stale["node_id"] == entry["node_id"])
            .unwrap();
        assert_eq!(entry["reasons"], stale["reasons"]);
    }

    let mut legacy = created["campaign"].clone();
    legacy["expected_revision"] = json!(1);
    let legacy_nodes = legacy["nodes"].as_array_mut().unwrap();
    legacy_nodes.reverse();
    for saved in legacy_nodes {
        let saved = saved.as_object_mut().unwrap();
        saved.remove("priority");
        saved.remove("roi");
    }
    let (status, saved) = request(&app, Method::PUT, "/campaigns/patch", Some(legacy), true).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (_, _, reordered) = read(None).await;
    assert_eq!(reordered["launch_order"], expected);
    assert_eq!(reordered["priority_stall"], detail["priority_stall"]);

    let mut cleared = saved["campaign"].clone();
    cleared["expected_revision"] = json!(2);
    let beta = cleared["nodes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|node| node["id"] == "beta")
        .unwrap();
    beta["priority"] = Value::Null;
    beta["roi"] = Value::Null;
    let (status, put) = request(&app, Method::PUT, "/campaigns/patch", Some(cleared), true).await;
    assert_eq!(status, StatusCode::OK, "{put}");
    let (_, _, detail) = read(None).await;
    let beta = detail["launch_order"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["node_id"] == "beta")
        .unwrap();
    assert_eq!(
        beta,
        &json!({"node_id": "beta", "priority": null, "roi": null, "newly_unblocked": 2})
    );

    let (status, saved) = patch(
        &app,
        "alpha",
        json!({"expected_revision": 3, "stage": "ready"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (_, _, detail) = read(None).await;
    assert_eq!(
        detail["launch_order"][1],
        json!({"node_id": "alpha", "priority": "0", "roi": 7, "newly_unblocked": 1})
    );
    let (status, replaced) = patch(
        &app,
        "alpha",
        json!({"expected_revision": 4, "priority": null, "roi": null}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replaced}");
    let (_, _, detail) = read(None).await;
    let alpha = detail["launch_order"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["node_id"] == "alpha")
        .unwrap();
    assert_eq!(
        alpha,
        &json!({"node_id": "alpha", "priority": null, "roi": null, "newly_unblocked": 1})
    );

    for (field, value) in [
        ("priority", json!("3")),
        ("priority", json!(0)),
        ("roi", json!(-1)),
        ("roi", json!(101)),
        ("roi", json!(1.5)),
        ("roi", json!("7")),
    ] {
        let mut update = json!({"expected_revision": 5});
        update[field] = value;
        let (status, body) = patch(&app, "alpha", update).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}: {body}");
        assert_eq!(body["code"], "validation");
    }
    let mut invalid = replaced["campaign"].clone();
    invalid["expected_revision"] = json!(5);
    invalid["nodes"][0]["roi"] = json!(101);
    assert_eq!(
        request(
            &app,
            Method::PUT,
            "/campaigns/patch",
            Some(invalid.clone()),
            true
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY,
    );
    invalid["id"] = json!("invalid");
    assert_eq!(
        request(&app, Method::POST, "/campaigns", Some(invalid), true)
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY,
    );
    for field in ["launch_order", "priority_stall"] {
        let mut forbidden = replaced["campaign"].clone();
        forbidden["expected_revision"] = json!(5);
        forbidden[field] = Value::Null;
        for (method, url) in [
            (Method::PUT, "/campaigns/patch"),
            (Method::POST, "/campaigns"),
        ] {
            assert_eq!(
                request(&app, method, url, Some(forbidden.clone()), true)
                    .await
                    .0,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{field} is a read projection"
            );
        }
    }
    let (_, _, detail) = read(None).await;
    assert_eq!(detail["campaign"]["revision"], 5);
    let mut paused = detail["campaign"].clone();
    paused["expected_revision"] = json!(5);
    paused["status"] = json!("paused");
    assert_eq!(
        request(&app, Method::PUT, "/campaigns/patch", Some(paused), true)
            .await
            .0,
        StatusCode::OK,
    );
    let (_, _, detail) = read(None).await;
    assert_eq!(detail["launch_order"], json!([]));
    assert_eq!(detail["priority_stall"], json!([]));
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_campaign_node_limit_warns_once_and_rearms_pg() {
    use crate::services::observability::events::test_capture;
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let app = app(pool.clone());
    let id = uuid::Uuid::new_v4().to_string();
    let path = format!("/campaigns/{id}");
    let plan = |count: usize| {
        let nodes: Vec<_> = (0..count)
            .map(|i| {
                json!({"id": format!("land-{i}"), "title": "Land", "status": "completed",
                    "stage": "implement", "round": 1})
            })
            .collect();
        json!({"id": id, "title": "Landing", "status": "active", "round": 1, "nodes": nodes})
    };
    let assert_warnings = |count: usize, expected: usize| {
        let warnings: Vec<_> = test_capture::snapshot()
            .into_iter()
            .filter(|event| {
                event.event_type == "campaign_node_limit_near" && event.payload["campaign_id"] == id
            })
            .collect();
        assert_eq!(warnings.len(), expected, "after saving {count} nodes");
        for event in warnings {
            assert_eq!(
                event.payload,
                json!({"campaign_id": id, "node_count": 850, "node_limit": 1000,
                    "warn_threshold": 850, "status": "warn"})
            );
        }
    };
    test_capture::capture_async(async {
        let (status, created) =
            request(&app, Method::POST, "/campaigns", Some(plan(849)), true).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        assert!(created["campaign"].get("node_limit_warned_at").is_none());
        assert_warnings(849, 0);
        let mut revision = created["campaign"]["revision"].as_i64().unwrap();
        for (count, expected) in [(850, 1), (851, 1), (750, 1), (850, 1), (749, 1), (850, 2)] {
            let mut body = plan(count);
            if expected == 2 {
                body["expected_revision"] = json!(revision - 1);
                let (status, _) = request(&app, Method::PUT, &path, Some(body.clone()), true).await;
                assert_eq!(status, StatusCode::CONFLICT);
                assert_warnings(749, 1);
            }
            body["expected_revision"] = json!(revision);
            let (status, saved) = request(&app, Method::PUT, &path, Some(body), true).await;
            assert_eq!(status, StatusCode::OK, "{saved}");
            assert!(saved["campaign"].get("node_limit_warned_at").is_none());
            assert_warnings(count, expected);
            let (status, read) = request(&app, Method::GET, &path, None, true).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(read["campaign"], saved["campaign"]);
            revision = read["campaign"]["revision"].as_i64().unwrap();
        }
    })
    .await;
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_replace_prunes_stale_land_nodes_before_cap_and_allows_new_issue_node_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let app = app(pool.clone());
    let node = |id: String, status: &str| {
        json!({
            "id": id, "title": "checkpoint", "round": 1, "stage": "landing", "status": status
        })
    };
    let mut nodes: Vec<_> = (0..997)
        .map(|i| node(format!("issue-{i}"), "completed"))
        .collect();
    for (id, status) in [
        ("land-a", "completed"),
        ("land-b", "skipped"),
        ("land-edited", "completed"),
    ] {
        nodes.push(node(id.into(), status));
    }
    nodes[997]["pr_url"] = json!("https://github.com/org/repo/pull/9485");
    let mut put =
        json!({"id": "full", "title": "Landing", "round": 1, "status": "active", "nodes": nodes});
    let (status, _) = request(&app, Method::POST, "/campaigns", Some(put.clone()), true).await;
    assert_eq!(status, StatusCode::CREATED);
    sqlx::query("UPDATE campaigns SET document = jsonb_set(jsonb_set(jsonb_set(document,
        '{nodes,997,updated_at}', to_jsonb($1::text)), '{nodes,998,updated_at}', to_jsonb($1::text)),
        '{nodes,999,updated_at}', to_jsonb($1::text)) WHERE id = 'full'")
        .bind("2001-01-01T00:00:00Z").execute(&pool).await.unwrap();
    put["expected_revision"] = json!(1);
    put["nodes"][999]["title"] = json!("new evidence");
    put["nodes"]
        .as_array_mut()
        .unwrap()
        .push(node("issue-new".into(), "pending"));
    let mut too_many = put.clone();
    too_many["nodes"]
        .as_array_mut()
        .unwrap()
        .extend([node("x".into(), "pending"), node("y".into(), "pending")]);
    let (status, _) = request(&app, Method::PUT, "/campaigns/full", Some(too_many), true).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = request(
        &app,
        Method::PUT,
        "/campaigns/full",
        Some(put.clone()),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let nodes = body["campaign"]["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 999);
    assert!(nodes.iter().any(|n| n["id"] == "issue-new"));
    assert!(
        nodes
            .iter()
            .any(|n| n["id"] == "land-edited" && n["title"] == "new evidence")
    );
    let (status, _) = request(&app, Method::PUT, "/campaigns/full", Some(put), true).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let events: Vec<Value> = sqlx::query_scalar(
        "SELECT payload_json FROM observability_events WHERE event_type = 'campaign_land_nodes_pruned'
        AND payload_json->>'campaign_id' = 'full' ORDER BY id")
        .fetch_all(&pool).await.unwrap();
    assert_eq!(
        events,
        [json!({"campaign_id":"full", "revision":2,"nodes":[
            {"id":"land-a","status":"completed","completed_at":"2001-01-01T00:00:00Z","pr_number":9485},
            {"id":"land-b","status":"skipped","completed_at":"2001-01-01T00:00:00Z","pr_number":null}
        ]})]
    );
    let history = campaigns::history(&pool, "full").await.unwrap();
    assert_eq!(
        (
            history.len(),
            history[0].nodes.len(),
            history[1].nodes.len()
        ),
        (2, 999, 1000)
    );
    pool.close().await;
    fixture.drop().await;
}
