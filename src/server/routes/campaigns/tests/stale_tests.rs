use super::*;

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
    assert_eq!(listed["stale"], json!({"nodes": {"stale": expected}}));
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
    let pool = fixture.connect_and_migrate().await;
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

    let (_, read) = request(&app, Method::GET, "/campaigns/legacy", None, true).await;
    let mut update = read["campaign"].clone();
    update["expected_revision"] = json!(1);
    update["nodes"][1]["title"] = json!("Other, renamed");
    let (status, saved) = request(&app, Method::PUT, "/campaigns/legacy", Some(update), true).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "an old blocked node does not refuse a PUT: {saved}"
    );
    assert_eq!(saved["campaign"]["nodes"][0]["status"], "blocked");

    let (_, read) = request(&app, Method::GET, "/campaigns/legacy", None, true).await;
    assert_eq!(
        read["stale"],
        json!([{"node_id": "old-hold", "issue_url": null, "status": "blocked",
                "phase": null, "due_at": null, "wait": null,
                "reasons": ["blocked_without_wait"]}])
    );
    pool.close().await;
    fixture.drop().await;
}
