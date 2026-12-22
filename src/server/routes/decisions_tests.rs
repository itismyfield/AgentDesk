//! `POST /api/decisions` stores an ask under the hash of its requester's capability and posts
//! nothing; `GET /api/decisions/{id}` reads it back without the capability.
use super::*;
use axum::{
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{Request, StatusCode, header},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::net::SocketAddr;
use tower::ServiceExt;

const OWNER: &str = "x-agentdesk-decision-owner";
const CHANNEL: &str = "8211300001";

fn app(root: &std::path::Path, pool: sqlx::PgPool) -> Router {
    app_owned_by(root, pool, None)
}

fn app_owned_by(root: &std::path::Path, pool: sqlx::PgPool, owner: Option<u64>) -> Router {
    let mut config = crate::config::Config::default();
    config.server.host = "127.0.0.1".into();
    config.data.dir = root.join("data");
    config.discord.owner_id = owner;
    let state = AppState {
        config: Arc::new(config),
        pg_pool: Some(pool),
        broadcast_tx: crate::eventbus::new_broadcast(),
        batch_buffer: Default::default(),
        health_registry: None,
        cluster_instance_id: None,
    };
    let access = crate::server::dashboard_auth::DashboardAccess::new(&state.config);
    Router::new().nest("/api", api_router_with_dashboard_access(state, access))
}

/// One request from a local process, with the requester capability when given.
async fn call(
    app: &Router,
    (method, path): (&str, &str),
    capability: Option<&str>,
    body: &Value,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(capability) = capability {
        request = request.header(OWNER, capability);
    }
    let mut request = request.body(Body::from(body.to_string())).unwrap();
    let peer: SocketAddr = "127.0.0.1:9".parse().unwrap();
    request.extensions_mut().insert(ConnectInfo(peer));
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn ask_body(title: &str) -> Value {
    json!({"agent_id": "decision-asker", "target": {"channel_id": CHANNEL},
    "ref": "r1", "idempotency_key": "k1", "title": title, "context": "배경",
    "options": [
        {"label": "진행", "detail": "지금 한다", "recommendation_percent": 70},
        {"label": "축소", "detail": "작게 한다", "recommendation_percent": 30},
    ]})
}

async fn count(pool: &sqlx::PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
const REQUESTS: &str = "SELECT COUNT(*) FROM decision_requests";

/// An ask is stored once per idempotency key, only the capability's hash is kept, another
/// capability or payload cannot take the key, and nothing is queued for Discord.
#[tokio::test]
async fn decision_ask_stores_one_request_under_its_capability_hash_pg() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id)
         VALUES ('decision-asker', 'decision-asker', 'codex', $1)",
    )
    .bind(CHANNEL)
    .execute(&pool)
    .await
    .unwrap();
    let app = app(root.path(), pool.clone());
    let (mine, other) = ("ab".repeat(32), "cd".repeat(32));
    let post = ("POST", "/api/decisions");

    let (status, first) = call(&app, post, Some(&mine), &ask_body("질문")).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{first}");
    assert_eq!(first["publication"], "pending", "nothing is posted yet");
    assert_eq!(first["created"], true);
    let id = first["request_id"].as_str().unwrap().to_string();

    // Only the hash of the capability is stored.
    let stored: String = sqlx::query_scalar("SELECT capability_sha256 FROM decision_requests")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(stored, hex::encode(Sha256::digest(mine.as_bytes())));
    let leaked: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM decision_requests r WHERE row_to_json(r)::text LIKE '%' || $1 || '%'",
    )
    .bind(&mine)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(leaked, 0, "the capability itself is stored");
    assert_eq!(
        count(&pool, "SELECT COUNT(*) FROM decision_options").await,
        2
    );

    // The same key, payload and capability is the same request.
    let (status, again) = call(&app, post, Some(&mine), &ask_body("질문")).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{again}");
    assert_eq!(
        (again["request_id"].as_str(), &again["created"]),
        (Some(id.as_str()), &json!(false))
    );
    // The same channel spelled another way is still the same request.
    let mut spelled = ask_body("질문");
    spelled["target"]["channel_id"] = json!(format!("00{CHANNEL}"));
    let (status, again) = call(&app, post, Some(&mine), &spelled).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{again}");
    assert_eq!(again["request_id"].as_str(), Some(id.as_str()));
    // Another capability, or another payload, cannot take the key.
    for (capability, title) in [(&other, "질문"), (&mine, "다른 질문")] {
        let (status, refused) = call(&app, post, Some(capability), &ask_body(title)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(refused["error"], "idempotency_conflict");
    }
    assert_eq!(count(&pool, REQUESTS).await, 1);

    // A request without a capability, with one option or for an unknown agent stores nothing.
    let (status, _) = call(&app, post, None, &ask_body("질문")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let mut one_option = ask_body("질문");
    one_option["idempotency_key"] = json!("k2");
    one_option["options"].as_array_mut().unwrap().truncate(1);
    let (status, _) = call(&app, post, Some(&mine), &one_option).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let mut stranger = ask_body("질문");
    stranger["agent_id"] = json!("no-such-agent");
    let (status, _) = call(&app, post, Some(&mine), &stranger).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(count(&pool, REQUESTS).await, 1);

    // Only the requester reads its request: the capability that asked it, and nothing of the
    // capability or its hash comes back.
    let path = format!("/api/decisions/{id}");
    let read = ("GET", path.as_str());
    let (status, shown) = call(&app, read, Some(&mine), &json!(null)).await;
    assert_eq!(status, StatusCode::OK, "{shown}");
    assert_eq!(shown["title"], "질문");
    assert_eq!(shown["options"].as_array().map(Vec::len), Some(2));
    let text = shown.to_string();
    assert!(!text.contains(&mine) && !text.contains(&stored), "{text}");
    // Another requester's own request, asked under its own capability.
    let mut theirs = ask_body("남의 질문");
    theirs["idempotency_key"] = json!("k3");
    let (status, other_request) = call(&app, post, Some(&other), &theirs).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    for (who, capability) in [
        ("no capability", None),
        ("another requester's", Some(&other)),
    ] {
        let (status, refused) =
            call(&app, read, capability.map(String::as_str), &json!(null)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{who}: {refused}");
        let text = refused.to_string();
        assert!(
            !text.contains("질문") && !text.contains("진행"),
            "{who}: {text}"
        );
    }
    // An id nobody asked reads the same as a request that is not the caller's.
    let missing = format!("/api/decisions/{}", uuid::Uuid::new_v4());
    let (status, _) = call(&app, ("GET", missing.as_str()), Some(&mine), &json!(null)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    use crate::db::decisions::requests::{
        PublicationOutcome, begin_publication, settle_publication,
    };

    let request_id = uuid::Uuid::parse_str(&id).unwrap();
    let other_id = other_request["request_id"].as_str().unwrap();
    let other_path = format!("/api/decisions/{other_id}");
    let other_request_id = uuid::Uuid::parse_str(other_id).unwrap();
    for id in [request_id, other_request_id] {
        begin_publication(&pool, id, 11, 12, 13, &[]).await.unwrap();
    }
    let question = ask_body("질문");
    for (owner, body, path, outcome, expected) in [
        (
            &mine,
            &question,
            path.as_str(),
            None,
            ["posting", "11", "", "", ""],
        ),
        (
            &mine,
            &question,
            path.as_str(),
            Some((
                request_id,
                PublicationOutcome::Disabled {
                    thread_id: 14,
                    message_id: 15,
                },
            )),
            ["disabled", "11", "14", "15", ""],
        ),
        (
            &other,
            &theirs,
            other_path.as_str(),
            Some((
                other_request_id,
                PublicationOutcome::Rejected("decision_post_forbidden"),
            )),
            ["post_failed", "11", "", "", "decision_post_forbidden"],
        ),
    ] {
        if let Some((request_id, outcome)) = outcome {
            settle_publication(&pool, request_id, outcome)
                .await
                .unwrap();
        }
        let asked = match expected[0] {
            "post_failed" => StatusCode::BAD_GATEWAY,
            _ => StatusCode::ACCEPTED,
        };
        for (method, payload, expected_status) in [
            (post, body, asked),
            (("GET", path), &Value::Null, StatusCode::OK),
        ] {
            let (status, response) = call(&app, method, Some(owner), payload).await;
            assert_eq!(status, expected_status, "{response}");
            for (field, value) in [
                "publication",
                "forum_id",
                "forum_thread_id",
                "forum_message_id",
                "publication_error",
            ]
            .into_iter()
            .zip(expected)
            {
                assert_eq!(
                    response.get(field),
                    (!value.is_empty()).then(|| json!(value)).as_ref(),
                    "{response}"
                );
            }
        }
    }

    assert_eq!(
        count(&pool, "SELECT COUNT(*) FROM message_outbox").await,
        0,
        "an ask posts nothing"
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn decision_images_invalid_uploads_are_rejected_before_storage_pg() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id)
         VALUES ('decision-asker', 'decision-asker', 'codex', $1)",
    )
    .bind(CHANNEL)
    .execute(&pool)
    .await
    .unwrap();
    let app = app(root.path(), pool.clone());
    let mine = "ab".repeat(32);
    let mut body = ask_body("화면 선택");
    for images in [
        json!([{}]),
        json!([{"file": "/missing.png"}]),
        json!([{"file": "bm90IGFuIGltYWdl"}]),
        json!([{"file": "iVBORw0KGgo="}]),
        json!([{"file": PNG, "caption": "😀".repeat(513)}]),
        json!([{"file": "A".repeat(3 * 1024 * 1024)}]),
        json!([{"file": PNG, "place": "option:unknown"}]),
        json!(vec![json!({"file": PNG}); 5]),
    ] {
        body["images"] = images;
        let (status, reply) = call(&app, ("POST", "/api/decisions"), Some(&mine), &body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
        let error = reply["error"].as_str().unwrap();
        for rule in ["4", "MiB", "context", "option:"] {
            assert!(error.contains(rule), "{error}");
        }
    }
    assert_eq!(count(&pool, REQUESTS).await, 0);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn decision_record_only_ask_may_omit_target_and_reads_back_record_only_pg() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id)
         VALUES ('decision-asker', 'decision-asker', 'antigravity', $1)",
    )
    .bind(CHANNEL)
    .execute(&pool)
    .await
    .unwrap();
    let app = app(root.path(), pool.clone());
    let mine = "ab".repeat(32);
    let post = ("POST", "/api/decisions");
    let mut body = ask_body("질문");
    body.as_object_mut().unwrap().remove("target");

    let (status, refused) = call(&app, post, Some(&mine), &body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(refused["error"], "target_required");
    assert_eq!(count(&pool, REQUESTS).await, 0);

    body["record_only"] = json!(true);
    let (status, asked) = call(&app, post, Some(&mine), &body).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{asked}");
    let path = format!("/api/decisions/{}", asked["request_id"].as_str().unwrap());
    let (status, shown) = call(&app, ("GET", path.as_str()), Some(&mine), &json!(null)).await;
    assert_eq!(status, StatusCode::OK, "{shown}");
    assert_eq!(
        (&shown["record_only"], &shown["target_channel_id"]),
        (&json!(true), &json!(CHANNEL))
    );
    body["images"] = json!([{"file": PNG}]);
    let (status, _) = call(&app, post, Some(&mine), &body).await;
    assert_eq!(status, StatusCode::CONFLICT);
    body["idempotency_key"] = json!("with-images");
    let (status, with_images) = call(&app, post, Some(&mine), &body).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{with_images}");
    let (_, replay) = call(&app, post, Some(&mine), &body).await;
    assert_eq!(replay["request_id"], with_images["request_id"]);
    assert_eq!(replay["created"], false);
    pool.close().await;
    db.drop().await;
}

async fn wait_satisfied_nodes(app: &Router) -> [Vec<String>; 2] {
    let (listed, list) = call(app, ("GET", "/api/campaigns"), None, &Value::Null).await;
    let (shown, detail) = call(app, ("GET", "/api/campaigns/gate"), None, &Value::Null).await;
    assert_eq!((listed, shown), (StatusCode::OK, StatusCode::OK));
    [&list["stale"]["nodes"]["gate"], &detail["stale"]].map(|entries| {
        let entries = entries.as_array().into_iter().flatten();
        let satisfied = entries.filter(|entry| {
            let reasons = entry["reasons"].as_array();
            reasons.is_some_and(|reasons| reasons.contains(&json!("wait_satisfied")))
        });
        satisfied
            .filter_map(|entry| entry["node_id"].as_str().map(str::to_string))
            .collect()
    })
}

#[tokio::test]
async fn decision_approval_satisfies_only_its_bound_campaign_wait_pg() {
    use crate::db::decisions::{discussion, requests};

    let root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id)
         VALUES ('decision-asker', 'decision-asker', 'codex', $1)",
    )
    .bind(CHANNEL)
    .execute(&pool)
    .await
    .unwrap();
    let (owner, stranger) = (743_800_001_u64, 743_800_002_u64);
    let app = app_owned_by(root.path(), pool.clone(), Some(owner));
    let mine = "ab".repeat(32);
    let post = ("POST", "/api/decisions");
    let (head, moved_head) = ("a1".repeat(20), "b2".repeat(20));
    let (approve, reject) = (Some(1_i16), Some(2_i16));
    let cases = [
        (
            "approved",
            "landing_prep",
            Some(json!({"head_sha": head.to_uppercase()})),
            Some((owner, approve)),
        ),
        ("undecided", "landing_prep", Some(json!({})), None),
        (
            "rejected",
            "landing_prep",
            Some(json!({})),
            Some((owner, reject)),
        ),
        (
            "opinion-only",
            "landing_prep",
            Some(json!({})),
            Some((owner, None)),
        ),
        (
            "stranger",
            "landing_prep",
            Some(json!({})),
            Some((stranger, approve)),
        ),
        (
            "other-campaign",
            "landing_prep",
            Some(json!({"campaign_id": "elsewhere"})),
            Some((owner, approve)),
        ),
        (
            "other-node",
            "landing_prep",
            Some(json!({"node_id": "elsewhere"})),
            Some((owner, approve)),
        ),
        (
            "other-sha",
            "landing_prep",
            Some(json!({"head_sha": moved_head})),
            Some((owner, approve)),
        ),
        (
            "other-phase",
            "landing_prep",
            Some(json!({"phase": "review"})),
            Some((owner, approve)),
        ),
        (
            "earlier-attempt",
            "repair",
            Some(json!({})),
            Some((owner, approve)),
        ),
        ("unbound", "landing_prep", None, Some((owner, approve))),
    ];
    let ask = |node: &str, phase: &str, changed: &Option<Value>| {
        let mut body = ask_body(node);
        body["idempotency_key"] = json!(node);
        body["options"][0]["key"] = json!("go");
        body["options"][1]["key"] = json!("stop");
        if let Some(changed) = changed {
            let mut bound = json!({"campaign_id": "gate", "node_id": node, "phase": phase,
                "head_sha": head, "attempt": 0, "approve": "go"});
            for (field, value) in changed.as_object().unwrap() {
                bound[field] = value.clone();
            }
            body["campaign_wait"] = bound;
        }
        body
    };
    let due_at = (chrono::Utc::now() + chrono::Duration::days(1)).to_rfc3339();
    let (mut asked, mut nodes) = (Vec::new(), Vec::new());
    for &(node, phase, ref changed, _) in &cases {
        let (status, stored) = call(&app, post, Some(&mine), &ask(node, phase, changed)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{node}: {stored}");
        let id = stored["request_id"].as_str().unwrap().to_string();
        nodes.push(
            json!({"id": node, "title": node, "status": "blocked", "stage": "gate",
            "round": 1, "phase": phase, "head_sha": head, "due_at": due_at,
            "wait": {"kind": "decision", "ref": id}}),
        );
        asked.push(uuid::Uuid::parse_str(&id).unwrap());
    }
    let ledger = json!({"id": "gate", "title": "Gate", "status": "active", "round": 1,
        "nodes": nodes});
    let (status, created) = call(&app, ("POST", "/api/campaigns"), None, &ledger).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let attempts = |node: usize| created["campaign"]["nodes"][node]["attempts"].clone();
    assert_eq!((attempts(0), attempts(9)), (json!(0), json!(1)));
    let none: [Vec<String>; 2] = Default::default();
    assert_eq!(wait_satisfied_nodes(&app).await, none, "nothing is chosen");

    for (index, &(node, _, _, answer)) in cases.iter().enumerate() {
        let Some((actor, ordinal)) = answer else {
            continue;
        };
        let (id, serial) = (asked[index], index as u64);
        assert!(
            requests::begin_publication(&pool, id, 11, 12, 13, &[])
                .await
                .unwrap()
        );
        let posted = requests::PublicationOutcome::Disabled {
            thread_id: 7_438_100 + serial,
            message_id: 7_438_200 + serial,
        };
        assert!(
            requests::settle_publication(&pool, id, posted)
                .await
                .unwrap()
        );
        let request = requests::load(&pool, id).await.unwrap().unwrap();
        let said = (actor, 7_438_300 + serial);
        let admitted = discussion::admit(&pool, &request, said, ordinal, "답")
            .await
            .unwrap();
        assert!(admitted, "{node}");
    }
    let only = |node: &str| [vec![node.to_string()], vec![node.to_string()]];
    assert_eq!(wait_satisfied_nodes(&app).await, only("approved"));

    for (current_owner, expected) in [
        (Some(stranger), only("stranger")),
        (None, none.clone()),
        (Some(0), none.clone()),
    ] {
        let restarted = app_owned_by(root.path(), pool.clone(), current_owner);
        assert_eq!(
            wait_satisfied_nodes(&restarted).await,
            expected,
            "{current_owner:?}"
        );
    }

    let moved = json!({"expected_revision": 1, "head_sha": moved_head});
    let node = ("PATCH", "/api/campaigns/gate/nodes/approved");
    let (status, patched) = call(&app, node, None, &moved).await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(
        wait_satisfied_nodes(&app).await,
        none,
        "the candidate moved"
    );

    let bound = ask("approved", "landing_prep", &cases[0].2);
    let (status, replay) = call(&app, post, Some(&mine), &bound).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{replay}");
    assert_eq!(replay["created"], false);
    let mut rebound = bound.clone();
    rebound["campaign_wait"]["attempt"] = json!(1);
    let (status, refused) = call(&app, post, Some(&mine), &rebound).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    let stored = count(&pool, REQUESTS).await;
    for (field, value) in [
        ("approve", json!("진행")),
        ("approve", json!("missing")),
        ("head_sha", json!("a1b2c3d")),
        ("phase", json!("unknown")),
        ("attempt", Value::Null),
        ("extra", json!(1)),
    ] {
        let mut invalid = bound.clone();
        invalid["idempotency_key"] = json!(format!("invalid-{field}"));
        invalid["campaign_wait"][field] = value;
        let (status, refused) = call(&app, post, Some(&mine), &invalid).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}: {refused}");
        assert_eq!(refused["error"], "campaign_wait_invalid", "{field}");
    }
    assert_eq!(count(&pool, REQUESTS).await, stored);
    pool.close().await;
    db.drop().await;
}
