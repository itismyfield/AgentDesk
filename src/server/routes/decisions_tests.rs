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
const APPROVER: u64 = 8_211_300_002;

fn app(root: &std::path::Path, pool: sqlx::PgPool) -> Router {
    app_owned_by(root, pool, Some(APPROVER))
}

fn app_owned_by(root: &std::path::Path, pool: sqlx::PgPool, owner: Option<u64>) -> Router {
    let mut config = crate::config::Config::default();
    config.discord.owner_id = owner;
    config.server.host = "127.0.0.1".into();
    config.data.dir = root.join("data");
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

#[tokio::test]
async fn decision_ask_stores_one_request_under_its_capability_hash_pg() {
    let root = crate::config::runtime_root().unwrap();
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
    let app = app(&root, pool.clone());
    let (mine, other) = ("ab".repeat(32), "cd".repeat(32));
    let post = ("POST", "/api/decisions");

    let (status, first) = call(&app, post, Some(&mine), &ask_body("질문")).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{first}");
    assert_eq!(first["publication"], "pending", "nothing is posted yet");
    assert!(first.get("chat_reply").is_none());
    assert!(first.get("chat_instruction").is_none());
    assert_eq!(first["created"], true);
    let id = first["request_id"].as_str().unwrap().to_string();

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

    let (status, again) = call(&app, post, Some(&mine), &ask_body("질문")).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{again}");
    assert_eq!(
        (again["request_id"].as_str(), &again["created"]),
        (Some(id.as_str()), &json!(false))
    );
    let mut spelled = ask_body("질문");
    spelled["target"]["channel_id"] = json!(format!("00{CHANNEL}"));
    let (status, again) = call(&app, post, Some(&mine), &spelled).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{again}");
    assert_eq!(again["request_id"].as_str(), Some(id.as_str()));
    for (capability, title) in [(&other, "질문"), (&mine, "다른 질문")] {
        let (status, refused) = call(&app, post, Some(capability), &ask_body(title)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(refused["error"], "idempotency_conflict");
    }
    assert_eq!(count(&pool, REQUESTS).await, 1);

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

    let path = format!("/api/decisions/{id}");
    let read = ("GET", path.as_str());
    let (status, shown) = call(&app, read, Some(&mine), &json!(null)).await;
    assert_eq!(status, StatusCode::OK, "{shown}");
    assert_eq!(shown["title"], "질문");
    assert_eq!(shown["options"].as_array().map(Vec::len), Some(2));
    let text = shown.to_string();
    assert!(!text.contains(&mine) && !text.contains(&stored), "{text}");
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
            ["published", "11", "14", "15", ""],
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
            assert!(response.get("dm_state").is_none() && response.get("dm_error").is_none());
            if expected[0] == "published" {
                assert_eq!(
                    response["chat_reply"],
                    "결정 포럼 <#14>에 올렸어요. 답을 기다릴게요."
                );
            } else {
                assert!(response.get("chat_reply").is_none());
                assert!(response.get("chat_instruction").is_none());
            }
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

    let outcome_path = format!("{path}/result");
    let action = ("POST", outcome_path.as_str());
    let result = json!({"body": "처리를 완료했어요."});
    for capability in [None, Some(other.as_str())] {
        assert_eq!(
            call(&app, action, capability, &result).await.0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        call(&app, action, Some(&mine), &result).await.0,
        StatusCode::CONFLICT
    );
    use crate::db::decisions::discussion::{self, Admission, Source};
    let request = crate::db::decisions::requests::load(&pool, request_id)
        .await
        .unwrap()
        .unwrap();
    let selected = discussion::admit(
        &pool,
        &request,
        (
            APPROVER,
            Source::Dashboard {
                idempotency_key: None,
            },
        ),
        Some(&[1]),
        "진행",
    )
    .await
    .unwrap();
    let Admission::Recorded(event) = selected else {
        panic!("selection not recorded")
    };
    let (_, answered) = call(&app, ("GET", path.as_str()), Some(&mine), &Value::Null).await;
    assert_eq!(answered["forum_thread_id"], "14", "{answered}");
    assert!(answered.get("chat_reply").is_none(), "{answered}");
    assert_eq!(
        call(&app, action, Some(&mine), &result).await.0,
        StatusCode::CONFLICT
    );
    use crate::db::decisions::{
        AttemptState::{Delivered, Resolving},
        advance, reserve_first_attempt,
    };
    assert!(reserve_first_attempt(&pool, event, "ticket").await.unwrap());
    assert!(
        advance(&pool, event, (Resolving, Delivered), None, None)
            .await
            .unwrap()
    );
    assert_eq!(
        call(&app, action, Some(&mine), &json!({"body":"첫 줄\n둘째 줄"}))
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    for (body, expected, created) in [
        (result.clone(), StatusCode::ACCEPTED, true),
        (result.clone(), StatusCode::OK, false),
    ] {
        let (status, response) = call(&app, action, Some(&mine), &body).await;
        assert_eq!(status, expected);
        assert_eq!(response["created"], created);
    }
    assert_eq!(
        call(&app, action, Some(&mine), &json!({"body":"다른 결과"}))
            .await
            .0,
        StatusCode::CONFLICT
    );
    let shown = call(&app, read, Some(&mine), &Value::Null).await.1;
    assert_eq!(shown["selected_option"], 1);
    assert_eq!(shown["conclusion"], "처리를 완료했어요.");
    assert!(shown["closed_at"].is_string());
    let (_, open) = crate::db::decisions::inbox::page(&pool, Some("open"), None, 20, None)
        .await
        .unwrap();
    assert!(!open.iter().any(|item| item.request_id == request_id));
    let detail = crate::db::decisions::inbox::detail(&pool, request_id, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(json!(detail)["selection"]["ordinals"], json!([1]));
    assert_eq!(
        count(&pool, "SELECT COUNT(*) FROM decision_followups").await,
        1
    );
    assert_eq!(count(&pool, "SELECT COUNT(*) FROM message_outbox").await, 1);
    let body: String = sqlx::query_scalar("SELECT content FROM message_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(body, "이렇게 처리했어요: 처리를 완료했어요.");
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn decision_images_invalid_uploads_are_rejected_before_storage_pg() {
    let root = crate::config::runtime_root().unwrap();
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
    let app = app(&root, pool.clone());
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
    let root = crate::config::runtime_root().unwrap();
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
    let app = app(&root, pool.clone());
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

async fn nodes_with(app: &Router, reason: &str) -> Vec<String> {
    let ids = |stale: &Value| -> Vec<String> {
        let entries = stale.as_array().into_iter().flatten();
        entries
            .filter(|entry| entry["reasons"] == json!([reason]))
            .map(|entry| entry["node_id"].as_str().unwrap().to_string())
            .collect()
    };
    let (status, list) = call(app, ("GET", "/api/campaigns"), None, &Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let (status, one) = call(app, ("GET", "/api/campaigns/gate"), None, &Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{one}");
    let listed = ids(&list["stale"]["nodes"]["gate"]);
    assert_eq!(listed, ids(&one["stale"]), "list and detail disagree");
    listed
}

#[tokio::test]
async fn decision_approval_satisfies_only_its_bound_campaign_wait_pg() {
    use crate::db::decisions::{
        discussion::{Admission, Source, admit},
        requests::{PublicationOutcome, begin_publication, load, settle_publication},
    };

    let root = crate::config::runtime_root().unwrap();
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
    let app = app(&root, pool.clone());
    let mine = "ab".repeat(32);
    let post = ("POST", "/api/decisions");
    let sha = "ab".repeat(20);
    let ask = |node: &str, change: Value| {
        let mut body = ask_body("착지할까요?");
        body["idempotency_key"] = json!(node);
        body["options"] = json!([
            {"label": "승인", "key": "approve"},
            {"label": "거절", "key": "reject"},
        ]);
        body["campaign_wait"] = json!({"campaign_id": "gate", "node_id": node,
            "phase": "landing_prep", "head_sha": sha, "attempt": 0, "approve": "approve"});
        for (field, value) in change.as_object().into_iter().flatten() {
            body["campaign_wait"][field] = value.clone();
        }
        body
    };
    let owner_approves = Some((APPROVER, Some(1)));
    let mut unbound = ask("unbound", json!({}));
    unbound.as_object_mut().unwrap().remove("campaign_wait");
    let mut nodes = Vec::new();
    for (index, (node, body, said)) in [
        ("approved", ask("approved", json!({})), owner_approves),
        ("undecided", ask("undecided", json!({})), None),
        (
            "rejected",
            ask("rejected", json!({})),
            Some((APPROVER, Some(2))),
        ),
        ("withdrawn", ask("withdrawn", json!({})), None),
        ("opinion", ask("opinion", json!({})), Some((APPROVER, None))),
        (
            "stranger",
            ask("stranger", json!({})),
            Some((APPROVER + 1, Some(1))),
        ),
        (
            "other-campaign",
            ask("other-campaign", json!({"campaign_id": "elsewhere"})),
            owner_approves,
        ),
        (
            "other-node",
            ask("other-node", json!({"node_id": "approved"})),
            owner_approves,
        ),
        (
            "other-sha",
            ask("other-sha", json!({"head_sha": "cd".repeat(20)})),
            owner_approves,
        ),
        (
            "other-phase",
            ask("other-phase", json!({"phase": "review"})),
            owner_approves,
        ),
        (
            "repair",
            ask("repair", json!({"phase": "repair"})),
            owner_approves,
        ),
        ("unbound", unbound, owner_approves),
    ]
    .into_iter()
    .enumerate()
    {
        let (status, asked) = call(&app, post, Some(&mine), &body).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{node}: {asked}");
        let reference = asked["request_id"].as_str().unwrap();
        let id = uuid::Uuid::parse_str(reference).unwrap();
        let message_id = 100 + index as u64;
        begin_publication(&pool, id, 11, 12, 13, &[]).await.unwrap();
        let posted = PublicationOutcome::Disabled {
            thread_id: message_id,
            message_id,
        };
        assert!(settle_publication(&pool, id, posted).await.unwrap());
        if let Some((actor, ordinal)) = said {
            let request = load(&pool, id).await.unwrap().unwrap();
            let by = (actor, Source::Discord(message_id));
            let picks = ordinal.as_ref().map(std::slice::from_ref);
            let admission = admit(&pool, &request, by, picks, "답").await.unwrap();
            assert!(matches!(admission, Admission::Recorded(_)));
        }
        let phase = if node == "repair" {
            "repair"
        } else {
            "landing_prep"
        };
        nodes.push(
            json!({"id": node, "title": node, "status": "blocked", "stage": "gate",
            "phase": phase, "round": 1, "head_sha": sha.to_uppercase(),
            "due_at": chrono::Utc::now() + chrono::Duration::days(1),
            "wait": {"kind": "decision", "ref": reference}}),
        );
    }
    let campaign = json!({"id": "gate", "title": "Gate", "status": "active", "round": 1,
        "nodes": nodes});
    let (status, created) = call(&app, ("POST", "/api/campaigns"), None, &campaign).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");

    assert_eq!(nodes_with(&app, "wait_satisfied").await, ["approved"]);
    assert_eq!(nodes_with(&app, "wait_rejected").await, ["rejected"]);
    let withdrawn = nodes.iter().find(|node| node["id"] == "withdrawn").unwrap();
    let close = format!(
        "/api/decisions/{}/close",
        withdrawn["wait"]["ref"].as_str().unwrap()
    );
    let (status, closed) = call(
        &app,
        ("POST", &close),
        Some(&mine),
        &json!({"body": "철회"}),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{closed}");
    assert_eq!(
        nodes_with(&app, "wait_rejected").await,
        ["rejected", "withdrawn"]
    );
    let (_, detail) = call(&app, ("GET", "/api/campaigns/gate"), None, &Value::Null).await;
    let gates = detail["gates"].as_array().unwrap().iter();
    let waiting: Vec<_> = gates.map(|gate| &gate["node_id"]).collect();
    let mut undecided: Vec<_> = nodes.iter().map(|node| &node["id"]).collect();
    undecided.retain(|id| !["approved", "rejected", "withdrawn"].contains(&id.as_str().unwrap()));
    assert_eq!(waiting, undecided, "a decided wait needs nobody");

    for owner in [None, Some(0), Some(APPROVER + 2)] {
        let app = app_owned_by(&root, pool.clone(), owner);
        assert!(
            nodes_with(&app, "wait_satisfied").await.is_empty(),
            "{owner:?}"
        );
    }
    let node = ("PATCH", "/api/campaigns/gate/nodes/approved");
    let moved = json!({"expected_revision": 1, "head_sha": "cd".repeat(20)});
    let (status, patched) = call(&app, node, None, &moved).await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert!(nodes_with(&app, "wait_satisfied").await.is_empty());

    let asked = count(&pool, REQUESTS).await;
    let mut invalid = vec![
        ask("invalid", json!({"approve": "승인"})),
        ask("invalid", json!({"head_sha": "ab"})),
        ask("invalid", json!({"phase": "unknown"})),
        ask("invalid", json!({"attempt": -1})),
        ask("invalid", json!({"node_id": ""})),
    ];
    for field in [
        "campaign_id",
        "node_id",
        "phase",
        "head_sha",
        "attempt",
        "approve",
    ] {
        let mut body = ask("invalid", json!({}));
        body["campaign_wait"].as_object_mut().unwrap().remove(field);
        invalid.push(body);
    }
    for body in invalid {
        let (status, refused) = call(&app, post, Some(&mine), &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {refused}");
        assert_eq!(refused["error"], "campaign_wait_invalid");
    }
    let (_, same) = call(&app, post, Some(&mine), &ask("approved", json!({}))).await;
    assert_eq!(same["created"], false, "{same}");
    let rebound = ask("approved", json!({"attempt": 1}));
    let (status, refused) = call(&app, post, Some(&mine), &rebound).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(count(&pool, REQUESTS).await, asked);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn campaign_decision_takes_the_blocked_node_deadline_and_expires_pg() {
    let root = crate::config::runtime_root().unwrap();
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
    let app = app(&root, pool.clone());
    let mine = "ab".repeat(32);
    let sha = "ab".repeat(20);
    let node = |id: &str| {
        json!({"id": id, "title": id, "status": "running", "stage": "gate",
        "phase": "landing_prep", "round": 1, "head_sha": sha})
    };
    let mut blocked = node("blocked-first");
    blocked["status"] = json!("blocked");
    blocked["due_at"] = json!("2100-01-01T00:00:00Z");
    blocked["wait"] = json!({"kind": "human", "ref": "owner"});
    let campaign = json!({"id": "gate", "title": "Gate", "status": "active", "round": 1,
        "nodes": [blocked, node("asked-first")]});
    let (status, created) = call(&app, ("POST", "/api/campaigns"), None, &campaign).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");

    let mut paths = Vec::new();
    for (id, attempt) in [
        ("blocked-first", 0),
        ("asked-first", 0),
        ("unbound", 0),
        ("blocked-first", 1),
    ] {
        let mut body = ask_body("착지할까요?");
        body["idempotency_key"] = json!(format!("{id}-{attempt}"));
        body["options"] = json!([
            {"label": "승인", "key": "approve"},
            {"label": "거절", "key": "reject"},
        ]);
        if id != "unbound" {
            body["campaign_wait"] = json!({"campaign_id": "gate", "node_id": id,
                "phase": "landing_prep", "head_sha": sha, "attempt": attempt, "approve": "approve"});
        }
        let post = ("POST", "/api/decisions");
        let (status, asked) = call(&app, post, Some(&mine), &body).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{asked}");
        paths.push(format!(
            "/api/decisions/{}",
            asked["request_id"].as_str().unwrap()
        ));
    }
    let patch = ("PATCH", "/api/campaigns/gate/nodes/asked-first");
    let reference = paths[1].rsplit('/').next().unwrap();
    let block = json!({"expected_revision": 1, "status": "blocked",
        "due_at": "2100-02-01T00:00:00Z", "wait": {"kind": "decision", "ref": reference}});
    let (status, patched) = call(&app, patch, None, &block).await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    let mut deadlines = Vec::new();
    for path in &paths {
        let (_, shown) = call(&app, ("GET", path.as_str()), Some(&mine), &Value::Null).await;
        deadlines.push(shown["expires_at"].clone());
    }
    assert_eq!(
        json!(deadlines),
        json!(["2100-01-01T00:00:00Z", "2100-02-01T00:00:00Z", null, null])
    );

    let elapsed = json!({"expected_revision": 2, "due_at": "2020-01-01T00:00:00Z"});
    let (status, patched) = call(&app, patch, None, &elapsed).await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    crate::services::routines::RoutineStore::new_with_timezone_and_checkpoint_limit(
        Arc::new(pool.clone()),
        "UTC",
        4096,
    )
    .settle_decision_waits()
    .await
    .unwrap();
    let mut ended = Vec::new();
    for path in &paths {
        let (_, shown) = call(&app, ("GET", path.as_str()), Some(&mine), &Value::Null).await;
        ended.push(json!([shown["lifecycle"], shown["conclusion"]]));
    }
    assert_eq!(
        json!(ended),
        json!([
            ["open", null],
            ["closed", "기한 만료"],
            ["open", null],
            ["open", null]
        ])
    );
    let (_, detail) = call(&app, ("GET", "/api/campaigns/gate"), None, &Value::Null).await;
    assert_eq!(detail["stale"][0]["node_id"], "asked-first", "{detail}");
    assert_eq!(
        detail["stale"][0]["reasons"],
        json!(["wait_rejected", "overdue"])
    );
    pool.close().await;
    db.drop().await;
}

#[test]
fn decision_display_agent_name_precedence() {
    let mut config = crate::config::Config::default();
    config
        .agents
        .push(serde_yaml::from_str("id: asker\nname: English\nname_ko: 한글").unwrap());
    let name = |config: &crate::config::Config| {
        crate::db::decisions::requests::agent_name(Some(config), "asker")
    };
    assert_eq!(name(&config), "한글");
    config.agents[0].name_ko = Some("   ".into());
    assert_eq!(name(&config), "English");
    config.agents[0].name.clear();
    assert_eq!(name(&config), "asker");
}

#[tokio::test]
async fn decision_display_claim_preserves_names_and_hides_private_relations_pg() {
    use crate::db::decisions::{
        inbox,
        requests::{self, NewRequest, Scope},
    };
    use uuid::Uuid;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::raw_sql(
        "INSERT INTO projects (id,workspace_id,name,status,pipeline_revision,private)
         VALUES ('public','space','Original','active',1,false),('secret','private-space','Secret','active',1,true);
         INSERT INTO project_pipeline_revisions (id,project_id,revision,definition,actor,reason)
         VALUES ('00000000-0000-0000-0000-000000000001','public',1,'{}','asker','test');
         INSERT INTO project_items (uid,project_id,id,title,status)
         VALUES ('00000000-0000-0000-0000-000000000002','public','item','Original item','draft');
         INSERT INTO stage_runs (id,item_uid,pipeline_revision_id,stage_id,attempt,kind,owner,input_digest,input,executor,control_epoch,state)
         VALUES ('00000000-0000-0000-0000-000000000003','00000000-0000-0000-0000-000000000002',
                 '00000000-0000-0000-0000-000000000001','review',1,'ask','server','x','{}','{}',1,'reserved');"
    ).execute(&pool).await.unwrap();
    let run = Uuid::from_u128(3);
    let mut tx = pool.begin().await.unwrap();
    let mut ids = Vec::new();
    for (key, stage, record_only, scope) in [
        ("stage", Some(run), false, Scope::Forum),
        ("review", None, true, Scope::Forum),
        ("private", None, true, Scope::Forum),
        ("dm", None, true, Scope::Dm),
        ("v1", None, false, Scope::Forum),
    ] {
        ids.push(
            requests::create_on_tx(
                &mut tx,
                &NewRequest {
                    agent_id: "asker",
                    logical_channel_id: 1,
                    target_channel_id: 1,
                    request_ref: key,
                    idempotency_key: key,
                    title: "Question",
                    record_only,
                    scope,
                    recipient: Some("42"),
                    stage_run_id: stage,
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .unwrap(),
        );
    }
    for (id, project, actor, kind) in [
        (ids[0], "secret", "asker", "goal_asked"),
        (ids[1], "public", "asker", "rule_answer"),
        (ids[1], "public", "asker", "goal_asked"),
        (ids[1], "secret", "stranger", "goal_asked"),
        (ids[2], "public", "asker", "rule_answer"),
        (ids[2], "secret", "asker", "goal_asked"),
        (ids[3], "secret", "asker", "goal_asked"),
        (ids[4], "public", "asker", "goal_asked"),
    ] {
        sqlx::query("INSERT INTO project_events (project_id,kind,actor,payload) VALUES ($1,$2,$3,jsonb_build_object('request',$4::uuid))")
            .bind(project).bind(kind).bind(actor).bind(id).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
    let before = requests::load(&pool, ids[0]).await.unwrap().unwrap();
    assert_eq!(before.workspace_id.as_deref(), Some("space"));
    assert_eq!(before.item_title.as_deref(), Some("Original item"));
    assert_eq!(before.project_name.as_deref(), Some("Original"));
    assert!(before.related_project && before.display.is_none());
    let private = requests::load(&pool, ids[2]).await.unwrap().unwrap();
    assert!(
        private.related_project && private.workspace_id.is_none() && private.project_name.is_none()
    );
    for id in &ids[..3] {
        assert!(
            requests::claim_display(
                &pool,
                *id,
                Some(11),
                None,
                (12, 13),
                &[],
                ("First asker", true)
            )
            .await
            .unwrap()
        );
    }
    assert!(
        requests::claim_display(
            &pool,
            ids[3],
            None,
            Some(55),
            (12, 13),
            &[],
            ("DM asker", false)
        )
        .await
        .unwrap()
    );
    assert!(
        requests::begin_publication(&pool, ids[4], 11, 12, 13, &[])
            .await
            .unwrap()
    );
    assert!(
        requests::load(&pool, ids[4])
            .await
            .unwrap()
            .unwrap()
            .display
            .is_none()
    );
    sqlx::raw_sql("UPDATE projects SET name='Renamed' WHERE id='public'; UPDATE project_items SET title='Renamed item'")
        .execute(&pool).await.unwrap();
    assert!(
        !requests::claim_display(
            &pool,
            ids[0],
            Some(11),
            None,
            (12, 13),
            &[],
            ("Renamed asker", false)
        )
        .await
        .unwrap()
    );
    let held = requests::load(&pool, ids[0])
        .await
        .unwrap()
        .unwrap()
        .display
        .unwrap()
        .0;
    assert_eq!(
        (held.version, held.quiet, held.agent_name.as_str()),
        (2, true, "First asker")
    );
    assert_eq!(held.item_title.as_deref(), Some("Original item"));
    assert_eq!(held.project_name.as_deref(), Some("Original"));
    let (_, entries) = inbox::page(&pool, None, None, 100, None).await.unwrap();
    assert_eq!(entries.len(), 4);
    for (id, name, project, item) in [
        (
            ids[0],
            "First asker",
            Some("Original"),
            Some("Original item"),
        ),
        (ids[1], "First asker", Some("Original"), None),
        (ids[2], "First asker", None, None),
        (ids[4], "asker", None, None),
    ] {
        let listed = json!(entries.iter().find(|entry| entry.request_id == id).unwrap());
        let detail = json!(inbox::detail(&pool, id, None).await.unwrap().unwrap());
        for view in [listed, detail] {
            assert_eq!(view["agent_name"], name);
            assert_eq!(view["project_name"], json!(project));
            assert_eq!(view["item_title"], json!(item));
            assert!(view.get("display").is_none() && view.get("frozen_display").is_none());
        }
    }
    assert!(
        inbox::detail(&pool, ids[3], Some("other"))
            .await
            .unwrap()
            .is_none()
    );
    let dm = json!(
        inbox::detail(&pool, ids[3], Some("42"))
            .await
            .unwrap()
            .unwrap()
    );
    assert!(dm["project_name"].is_null());
    sqlx::query("UPDATE projects SET private=true WHERE id='public'")
        .execute(&pool)
        .await
        .unwrap();
    let hidden = json!(inbox::detail(&pool, ids[0], None).await.unwrap().unwrap());
    assert!(hidden["project_name"].is_null() && hidden["item_title"].is_null());
    assert_eq!(hidden["agent_name"], "First asker");
    pool.close().await;
    db.drop().await;
}
