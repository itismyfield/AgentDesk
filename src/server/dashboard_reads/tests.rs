use std::sync::atomic::AtomicUsize;

use axum::body::Body;
use axum::extract::State;
use axum::middleware::{from_fn, from_fn_with_state};
use axum::routing::get;
use axum::{Extension, Json, Router};
use futures::future::join_all;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::time::advance;
use tower::ServiceExt;

use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::db::user_sessions::Secret;
use crate::eventbus::new_broadcast;
use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};

const USERS: Topics = &[Topic::User];

struct Source {
    value: AtomicU64,
    reads: AtomicUsize,
    open: Semaphore,
}

async fn read_value(State(source): State<Arc<Source>>) -> Json<u64> {
    source.reads.fetch_add(1, Ordering::SeqCst);
    let value = source.value.load(Ordering::SeqCst);
    source.open.acquire().await.unwrap().forget();
    Json(value)
}

async fn write_value(State(source): State<Arc<Source>>) {
    source.value.fetch_add(1, Ordering::SeqCst);
}

fn source(open: usize) -> Arc<Source> {
    Arc::new(Source {
        value: AtomicU64::new(1),
        reads: AtomicUsize::new(0),
        open: Semaphore::new(open),
    })
}

fn app(source: &Arc<Source>, reads: &Arc<DashboardReads>) -> Router {
    let value = get(read_value).post(write_value);
    Router::new()
        .route("/value", value.layer(from_fn_with_state(USERS, shared)))
        .route_layer(from_fn(count_own_writes))
        .layer(Extension(Arc::clone(reads)))
        .with_state(Arc::clone(source))
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

impl Reply {
    fn etag(&self) -> &str {
        self.headers[header::ETAG].to_str().unwrap()
    }
}

async fn send(app: &Router, method: Method, path: &str, extra: &[(&str, &str)]) -> Reply {
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in extra {
        request = request.header(*name, *value);
    }
    reply(app, request.body(Body::empty()).unwrap()).await
}

async fn reply(app: &Router, request: Request) -> Reply {
    let (parts, body) = app.clone().oneshot(request).await.unwrap().into_parts();
    let body = to_bytes(body, usize::MAX).await.unwrap();
    Reply {
        status: parts.status,
        headers: parts.headers,
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    }
}

async fn read(app: &Router, path: &str) -> Reply {
    send(app, Method::GET, path, &[]).await
}

#[tokio::test]
async fn hundred_readers_share_one_read_and_a_change_during_it_is_not_hidden() {
    let source = source(0);
    let (_listening, listener) = watch::channel(true);
    let reads = DashboardReads::new(listener);
    let app = app(&source, &reads);
    let early: Vec<_> = (0..100)
        .map(|_| {
            let app = app.clone();
            tokio::spawn(async move { read(&app, "/value?b=2&a=1").await.body })
        })
        .collect();
    let started = async || match source.reads.load(Ordering::SeqCst) {
        0 => Err("no read started".to_owned()),
        _ => Ok(()),
    };
    poll_within(started, WAIT_CAP, "first read").await.unwrap();
    source.value.store(2, Ordering::SeqCst);
    reads.changed("user");
    let late = {
        let app = app.clone();
        tokio::spawn(async move { read(&app, "/value?a=1&b=2").await.body })
    };
    tokio::task::yield_now().await;
    source.open.add_permits(200);

    let early = await_within(join_all(early), WAIT_CAP).await;
    let old = early
        .into_iter()
        .filter(|body| *body.as_ref().unwrap() == json!(1));
    assert_eq!(old.count(), 1, "only the read that was running may see it");
    assert_eq!(await_within(late, WAIT_CAP).await.unwrap(), json!(2));
    assert_eq!(source.reads.load(Ordering::SeqCst), 2);

    send(&app, Method::POST, "/value", &[]).await;
    assert_eq!(read(&app, "/value?a=1&b=2").await.body, json!(3));
    let head = send(&app, Method::HEAD, "/value?a=1&b=2", &[]).await;
    assert_eq!(head.headers[header::CONTENT_LENGTH], "1");
    assert_eq!(head.body, Value::Null);
}

#[tokio::test(start_paused = true)]
async fn quiet_minute_is_all_304_and_a_lost_listener_limits_reuse_to_five_seconds() {
    let source = source(1_000);
    let (listening, listener) = watch::channel(true);
    let app = app(&source, &DashboardReads::new(listener));
    let first = read(&app, "/value").await;
    assert_eq!(first.status, StatusCode::OK);
    assert_eq!(first.headers[header::CACHE_CONTROL], "no-cache");
    let known = [("if-none-match", first.etag())];
    for second in 1..=60 {
        advance(Duration::from_secs(1)).await;
        let again = send(&app, Method::GET, "/value", &known).await;
        assert_eq!(again.status, StatusCode::NOT_MODIFIED, "{second}s");
    }
    assert_eq!(source.reads.load(Ordering::SeqCst), 2);

    source.value.store(9, Ordering::SeqCst);
    assert_eq!(read(&app, "/value").await.body, json!(1));
    listening.send_replace(false);
    assert_eq!(read(&app, "/value").await.body, json!(9));
    source.value.store(10, Ordering::SeqCst);
    advance(Duration::from_secs(5)).await;
    assert_eq!(read(&app, "/value").await.body, json!(9));
    advance(Duration::from_secs(1)).await;
    assert_eq!(read(&app, "/value").await.body, json!(10));
}

fn server(pool: &PgPool, config: crate::config::Config) -> Router {
    let bus = new_broadcast();
    let reads = crate::server::dashboard_events::spawn(pool, bus.clone());
    let pool = Some(pool.clone());
    crate::server::routes::api_router_with_pg(config, bus, Default::default(), None, pool)
        .layer(Extension(reads))
}

#[tokio::test]
async fn dashboard_reads_share_one_query_and_take_at_most_four_connections_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(8).await;
    let other_node = db.connect_and_migrate().await;
    let app = server(&pool, Default::default());
    let waiting = async |count: i64| {
        let waiting = async || {
            let found: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM pg_stat_activity
                 WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .fetch_one(&other_node)
            .await
            .unwrap();
            if found == count {
                Ok(())
            } else {
                Err(found.to_string())
            }
        };
        poll_within(waiting, WAIT_CAP, "reads held by the lock").await
    };
    let mut lock = other_node.begin().await.unwrap();
    sqlx::query("LOCK TABLE dashboard_users IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let ask = |path: String| {
        let app = app.clone();
        tokio::spawn(async move { read(&app, &path).await })
    };
    let hundred: Vec<_> = (0..100).map(|_| ask("/users".into())).collect();
    waiting(1).await.unwrap();
    let others: Vec<_> = (0..3).map(|n| ask(format!("/users?n={n}"))).collect();
    waiting(4).await.unwrap();

    let refused = await_within(ask("/users?n=busy".into()), WAIT_CAP).await;
    let refused = refused.unwrap();
    assert_eq!(refused.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(refused.body["context"]["reason"], "dashboard_busy");
    assert_eq!(refused.headers[header::RETRY_AFTER], "1");
    waiting(4).await.unwrap();
    let message = sqlx::query("INSERT INTO kv_meta (key, value) VALUES ('message', 'handled')");
    await_within(message.execute(&pool), WAIT_CAP)
        .await
        .unwrap();

    lock.commit().await.unwrap();
    for reply in join_all(hundred.into_iter().chain(others)).await {
        let reply = reply.unwrap();
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.body["users"][0]["role"], "owner");
    }

    sqlx::query(
        "INSERT INTO dashboard_users (id, name, color, role, discord_user_id)
         VALUES ('u_member', '다른 노드', '#404040', 'member', '43')",
    )
    .execute(&other_node)
    .await
    .unwrap();
    let seen = async || match read(&app, "/users").await.body["users"][1]["name"].as_str() {
        Some("다른 노드") => Ok(()),
        other => Err(format!("{other:?}")),
    };
    let limit = Duration::from_secs(2);
    poll_within(seen, limit, "change made on another node")
        .await
        .unwrap();
    drop(app);
    pool.close().await;
    other_node.close().await;
    db.drop().await;
}

#[tokio::test]
async fn own_writes_are_read_back_before_any_notice_arrives_pg() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id)
         VALUES ('asker', 'asker', 'codex', '8211300001')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let mut config = crate::config::Config::default();
    config.discord.owner_id = Some(42);
    config.data.dir = root.path().join("data");
    let host = format!("127.0.0.1:{}", config.server.port);
    let (bus, kept) = (new_broadcast(), Some(pool.clone()));
    let app =
        crate::server::routes::api_router_with_pg(config, bus, Default::default(), None, kept)
            .layer(Extension(DashboardReads::new(watch::channel(false).1)));
    let ask = json!({
        "agent_id": "asker", "target": {"channel_id": "8211300001"}, "ref": "r1", "title": "질문",
        "options": [
            {"label": "진행", "detail": "지금", "recommendation_percent": 70},
            {"label": "축소", "detail": "작게", "recommendation_percent": 30},
        ],
    });
    let note = json!({
        "period_start": "2026-12-24", "period_end": "2026-12-24", "title": "노트",
        "messages": [], "data_model": {},
    });
    let calendar = "/calendar/entries?from=2026-12-24&to=2026-12-25";
    let pairings = (Method::POST, "/user-session/pairings", json!({}));
    let paired: fn(&Value) -> &Value = |body| &body["users"][0]["discord_user_id"];
    let open: fn(&Value) -> &Value = |body| &body["open_count"];
    let noted: fn(&Value) -> &Value = |body| &body["entries"][0]["title"];
    let mut stale = vec![];
    for ((path, field), written, (method, target, body)) in [
        (("/users", paired), json!("42"), pairings),
        (
            ("/decision-inbox", open),
            json!(1),
            (Method::POST, "/decisions", ask),
        ),
        (
            (calendar, noted),
            json!("노트"),
            (Method::PUT, "/release-notes", note),
        ),
    ] {
        let before = read(&app, path).await;
        assert_eq!(before.status, StatusCode::OK, "{path}: {}", before.body);
        assert_ne!(*field(&before.body), written);
        let peer = std::net::SocketAddr::from(([127, 0, 0, 1], 9));
        let request = Request::builder()
            .method(method)
            .uri(target)
            .header("host", &host)
            .header("origin", format!("http://{host}"))
            .header("content-type", "application/json")
            .header("x-agentdesk-decision-owner", "ab".repeat(32))
            .extension(axum::extract::ConnectInfo(peer))
            .body(Body::from(body.to_string()))
            .unwrap();
        let done = reply(&app, request).await;
        assert!(done.status.is_success(), "{target}: {}", done.body);
        let after = read(&app, path).await.body;
        if *field(&after) != written {
            stale.push(format!("{target}: {after}"));
        }
    }
    assert!(stale.is_empty(), "{stale:#?}");
    drop(app);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn kept_owner_calendar_is_never_given_to_another_viewer_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut config = crate::config::Config::default();
    config.discord.owner_id = Some(42);
    config.integrations.google_calendar = Some(crate::config::GoogleCalendarConfig {
        owner_id: "42".into(),
        calendar_id: "primary".into(),
        credentials_file: "/nonexistent/credentials.json".into(),
    });
    let owner = Secret::generate();
    sqlx::query(
        "INSERT INTO user_sessions (token_hash, user_id, discord_user_id, secure, expires_at)
         VALUES ($1, 'u_owner', '42', TRUE, NOW() + INTERVAL '30 days')",
    )
    .bind(&owner.hash)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(
        "INSERT INTO google_calendar_sync (owner_id, calendar_id, checked_at, synced_at)
         VALUES ('42', 'primary', NOW(), NOW());
         INSERT INTO google_calendar_events (owner_id, calendar_id, event_id, title, description,
             start_date, end_date, updated_at)
         VALUES ('42', 'primary', 'e', 'owner-only', '', '2026-12-24', '2026-12-25', NOW());",
    )
    .execute(&pool)
    .await
    .unwrap();
    let app = server(&pool, config);
    let cookie = format!("adk_user_session={}", owner.token);
    let path = "/calendar/entries?from=2026-12-24&to=2026-12-25";
    for _ in 0..2 {
        let own = send(&app, Method::GET, path, &[("cookie", &cookie)]).await;
        assert_eq!(own.body["entries"][0]["title"], "owner-only");
        assert_eq!(own.headers[header::CACHE_CONTROL], "private, no-cache");
        let stranger = send(&app, Method::GET, path, &[("if-none-match", own.etag())]).await;
        assert_eq!(stranger.status, StatusCode::OK);
        assert_eq!(stranger.body["entries"], json!([]));
        assert_eq!(stranger.body["sources"]["google"]["status"], "restricted");
        let owner_only = [("cookie", cookie.as_str())];
        let tasks = send(&app, Method::GET, "/my-tasks", &owner_only).await;
        assert_eq!(tasks.status, StatusCode::OK);
        let refused = read(&app, "/my-tasks").await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN);
    }
    drop(app);
    pool.close().await;
    db.drop().await;
}

async fn write_dashboard_batch(pool: &PgPool, commit: bool) -> uuid::Uuid {
    let id = uuid::Uuid::new_v4();
    let mut tx = pool.begin().await.unwrap();
    for sql in [
        "INSERT INTO decision_requests (request_id, requester_agent_id, logical_channel_id,
            target_channel_id, request_ref, idempotency_key, payload_sha256, capability_sha256,
            title, context, record_only)
         VALUES ($1, 'asker', '1', '1', $1::uuid::text, $1::uuid::text, '', '',
            'private title', 'private body', true)",
        "INSERT INTO projects (id, workspace_id, name, status, pipeline_revision)
         VALUES ($1::uuid::text, 'lab', 'private title', 'planned', 1)",
        "INSERT INTO project_items (uid, project_id, id, title, body, status)
         VALUES ($1, $1::uuid::text, $1::uuid::text, 'private title', 'private body', 'draft')",
        "UPDATE project_items SET status = 'running', board_stage = 'review' WHERE uid = $1",
        "INSERT INTO my_tasks (owner_id, id, fields, sync_state, actor)
         VALUES ('42', $1, '{\"title\":\"private title\"}', 'synced', '{}')",
    ] {
        sqlx::query(sql).bind(id).execute(&mut *tx).await.unwrap();
    }
    if commit {
        tx.commit().await
    } else {
        tx.rollback().await
    }
    .unwrap();
    id
}

async fn ready_reads(pool: &PgPool, bus: &crate::eventbus::BroadcastTx) -> Arc<DashboardReads> {
    let reads = crate::server::dashboard_events::spawn(pool, bus.clone());
    assert!(
        *await_within(reads.listening.clone().wait_for(|ready| *ready), WAIT_CAP)
            .await
            .unwrap()
    );
    reads
}

#[tokio::test]
async fn two_nodes_relay_commits_not_rollbacks_for_decisions_stages_and_tasks_pg() {
    if let Some(dir) = std::env::var_os("ADK_ISOLATED_DASHBOARD_BENCH") {
        serve_dashboard_bench(std::path::Path::new(&dir)).await;
        return;
    }
    use crate::server::ws::dashboard_relay_tests::{connect, next};

    let db = TestPostgresDb::create().await;
    let a = db.connect_and_migrate().await;
    let b = db.connect_and_migrate().await;
    let (bus_a, bus_b) = (new_broadcast(), new_broadcast());
    let (reads_a, reads_b) = tokio::join!(ready_reads(&a, &bus_a), ready_reads(&b, &bus_b));
    let (mut socket_a, mut socket_b) = tokio::join!(connect(&bus_a, ""), connect(&bus_b, ""));
    for writer in [&a, &b] {
        let undone = write_dashboard_batch(writer, false).await;
        let id = write_dashboard_batch(writer, true).await;
        let delivery = async {
            for socket in [&mut socket_a, &mut socket_b] {
                for (topic, op, project, revision, hint) in [
                    ("decision", "created", None, None, Value::Null),
                    ("project", "created", Some(id), Some(1), Value::Null),
                    (
                        "project_item",
                        "created",
                        Some(id),
                        Some(1),
                        json!({"board_stage":"$todo"}),
                    ),
                    (
                        "project_item",
                        "updated",
                        Some(id),
                        Some(2),
                        json!({"board_stage":"review"}),
                    ),
                    ("my_task", "created", None, Some(1), Value::Null),
                ] {
                    let wire = loop {
                        let frame = next(socket).await;
                        if frame["type"] != "dashboard_resync" {
                            break frame;
                        }
                        assert_eq!(frame["data"], json!({"reason":"listener_reconnected"}));
                    };
                    assert_ne!(wire["data"]["id"], json!(undone));
                    assert_eq!(wire["type"], "dashboard_changed");
                    assert_eq!(
                        wire["data"],
                        json!({
                            "id":id,"topic":topic,"op":op,"revision":revision,"project_id":project,"hint":hint
                        })
                    );
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(2), delivery)
            .await
            .unwrap();
    }
    drop((reads_a, reads_b, socket_a, socket_b));
    a.close().await;
    b.close().await;
    db.drop().await;
}

async fn serve_dashboard_bench(dir: &std::path::Path) {
    use crate::db::intake_outbox as inbox;
    use axum::middleware::Next;
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use std::io::Write;
    use tokio::io::{AsyncBufReadExt, BufReader};

    let dir = dir.canonicalize().unwrap();
    assert!(dir.starts_with(std::env::temp_dir().canonicalize().unwrap()));
    assert!(
        dir.file_name()
            .and_then(|v| v.to_str())
            .is_some_and(|v| v.starts_with("adk-dash-bench-"))
    );
    let node = std::env::var("ADK_DASHBOARD_BENCH_NODE").unwrap();
    assert!(matches!(node.as_str(), "a" | "b"));
    let details: Value =
        serde_json::from_slice(&std::fs::read(dir.join("fixture.json")).unwrap()).unwrap();
    let token = details["token"].as_str().unwrap();
    assert!(token.len() >= 24);
    let port: u16 = details[node.as_str()].as_u64().unwrap().try_into().unwrap();
    assert!((18791..18807).contains(&port));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    let sock = dir.join("socket").canonicalize().unwrap();
    assert_eq!(sock.parent(), Some(dir.as_path()));
    let options = PgConnectOptions::new()
        .socket(&sock)
        .port(25447)
        .database("dash_bench");
    if node == "a" {
        let admin = PgPoolOptions::new()
            .max_connections(2)
            .connect_with(
                options
                    .clone()
                    .username("bench_admin")
                    .password(details["database_credentials"]["admin"].as_str().unwrap()),
            )
            .await
            .unwrap();
        crate::db::postgres::migrate(&admin).await.unwrap();
        admin.close().await;
    }
    let role = format!("bench_{node}");
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect_with(
            options
                .username(&role)
                .password(
                    details["database_credentials"][node.as_str()]
                        .as_str()
                        .unwrap(),
                )
                .application_name(&role),
        )
        .await
        .unwrap();
    let root = crate::config::TestRuntimeRootGuard::new();
    let mut config = crate::config::Config::default();
    config.server.port = port;
    config.server.auth_token = Some(token.to_owned());
    config.discord.owner_id = Some(42);
    config.data.dir = root.path().join("data");
    let access = crate::server::dashboard_auth::DashboardAccess::new(&config);
    let bus = new_broadcast();
    let reads = ready_reads(&pool, &bus).await;
    let gate = source(0);
    let gated = app(&gate, &reads);
    let restricted = crate::server::routes::api_router_with_pg(
        config,
        bus.clone(),
        Default::default(),
        None,
        Some(pool.clone()),
    )
    .layer(Extension(Arc::clone(&reads)));
    let routes = Router::new()
        .nest("/api", restricted)
        .route(
            "/ws",
            get(crate::server::ws::ws_handler).with_state((bus.clone(), access)),
        )
        .layer(from_fn(|request: Request, next: Next| async move {
            match (request.method(), request.uri().path()) {
                (&Method::GET, "/ws" | "/api/users") | (&Method::PATCH, "/api/users/u_owner") => {
                    next.run(request).await
                }
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        }));
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            routes.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let respond = |value: Value| {
        println!("\nDASH_FIXTURE {value}");
        std::io::stdout().flush().unwrap();
    };
    respond(json!({"ready": std::process::id(), "port":port}));
    let mut input = BufReader::new(tokio::io::stdin()).lines();
    let mut pending = None;
    while let Some(cmd) = input.next_line().await.unwrap() {
        let result = match cmd.as_str() {
            "mark" | "burst" => {
                for n in 0..if cmd == "burst" { 257 } else { 1 } {
                    crate::eventbus::emit_event(&bus, "fixture_marker", json!(n));
                }
                Value::Null
            }
            "rollback" | "commit" => json!(write_dashboard_batch(&pool, cmd == "commit").await),
            "inflight" => {
                let one = gated.clone();
                pending = Some(tokio::spawn(async move { read(&one, "/value").await.body }));
                poll_within(
                    async || {
                        if gate.reads.load(Ordering::SeqCst) > 0 {
                            Ok(())
                        } else {
                            Err("waiting for read".to_owned())
                        }
                    },
                    WAIT_CAP,
                    "old snapshot",
                )
                .await
                .unwrap();
                Value::Null
            }
            "change" => {
                send(&gated, Method::POST, "/value", &[]).await;
                gate.open.add_permits(3);
                json!([
                    pending.take().unwrap().await.unwrap(),
                    read(&gated, "/value").await.body,
                    read(&gated, "/value").await.body,
                    gate.reads.load(Ordering::SeqCst)
                ])
            }
            "message" => {
                let id =
                    inbox::owner_fence_pg_tests::seed(&pool, "6000001", "pending", false).await;
                let row =
                    inbox::claim_pending_for_target(&pool, "fence-worker", "claude", "fixture")
                        .await
                        .unwrap()
                        .unwrap();
                json!(
                    row.id == id
                        && inbox::mark_accepted(&pool, id, "fixture").await.unwrap()
                        && inbox::mark_spawned(&pool, id, "fixture").await.unwrap()
                        && inbox::mark_done(&pool, id, "fixture").await.unwrap()
                )
            }
            _ => panic!("unknown fixture operation"),
        };
        respond(result);
    }
    task.abort();
    drop((reads, gated));
    pool.close().await;
}
