use adk_runtime::db::postgres;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use sqlx::Connection;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

struct TestServer {
    child: Mutex<Child>,
    port: u16,
    temp_dir: PathBuf,
    database: SmokeDatabase,
}

static TEMPLATE: OnceLock<SmokeDatabase> = OnceLock::new();

pub(super) struct SmokeDatabase {
    admin_url: String,
    name: String,
    pub(super) url: String,
}

impl SmokeDatabase {
    pub(super) fn create(upgrade: bool) -> Self {
        if upgrade {
            return Self::provision(None);
        }
        let template = TEMPLATE.get_or_init(|| {
            let db = Self::provision(None);
            let started = Instant::now();
            let url = db.url.clone();
            run_db(async move || {
                let pool = sqlx::PgPool::connect(&url).await.unwrap();
                let result = postgres::migrate(&pool).await;
                pool.close().await;
                result.expect("migrate E2E template");
            });
            eprintln!("e2e_db_migrate_us={}", started.elapsed().as_micros());
            assert_eq!(unsafe { libc::atexit(cleanup_shared_server) }, 0);
            db
        });
        Self::provision(Some(template))
    }

    fn provision(template: Option<&Self>) -> Self {
        let started = Instant::now();
        let base = postgres::postgres_test_database_url_base()
            .expect("PG required but POSTGRES_TEST_DATABASE_URL_BASE unset");
        let base = explicit_fixture_base(&base)
            .unwrap_or_else(|error| panic!("POSTGRES_TEST_DATABASE_URL_BASE: {error}"));
        let admin_db =
            std::env::var("POSTGRES_TEST_ADMIN_DB").unwrap_or_else(|_| "postgres".to_string());
        let name = format!("agentdesk_e2e_smoke_{}", uuid::Uuid::new_v4().simple());
        let admin_url = fixture_database_url(&base, &admin_db);
        let url = fixture_database_url(&base, &name);
        let mut sql = format!("CREATE DATABASE \"{name}\"");
        if let Some(source) = template {
            sql.push_str(&format!(" TEMPLATE \"{}\"", source.name));
        }
        Self::admin(&admin_url, sql).expect("create E2E database");
        eprintln!("e2e_db_create_us={}", started.elapsed().as_micros());
        Self {
            admin_url,
            url,
            name,
        }
    }

    fn drop_database(&self) {
        let name = &self.name;
        let sql = format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)");
        let _ = Self::admin(&self.admin_url, sql);
    }

    fn admin(admin_url: &str, sql: String) -> Result<(), sqlx::Error> {
        let admin_url = admin_url.to_owned();
        run_db(async move || {
            let mut connection = sqlx::PgConnection::connect(&admin_url).await?;
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                .execute(&mut connection)
                .await?;
            connection.close().await
        })
    }
}

impl Drop for SmokeDatabase {
    fn drop(&mut self) {
        self.drop_database();
    }
}

fn run_db<T: Send + 'static>(task: impl AsyncFnOnce() -> T + Send + 'static) -> T {
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(task())
    })
    .join()
    .unwrap()
}

fn explicit_fixture_base(base: &str) -> Result<url::Url, String> {
    let url = url::Url::parse(base).map_err(|error| format!("not a URL: {error}"))?;
    let Some(host) = url.host_str().filter(|host| !host.is_empty()) else {
        return Err("the URL must name a host".to_string());
    };
    if host.starts_with('/') || host.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("%2f")) {
        return Err("a Unix socket is not a supported fixture host".to_string());
    }
    if url.port().is_none() {
        return Err("the URL must name a port".to_string());
    }
    Ok(url)
}

fn fixture_database_url(base: &url::Url, database: &str) -> String {
    let mut url = base.clone();
    url.set_path(&format!("/{database}"));
    url.set_query(None);
    let mut query = base
        .query_pairs()
        .filter(|(key, _)| key != "dbname")
        .peekable();
    if query.peek().is_some() {
        url.query_pairs_mut().extend_pairs(query);
    }
    let options: sqlx::postgres::PgConnectOptions = url
        .as_str()
        .parse()
        .expect("fixture database URL does not parse");
    assert_eq!(options.get_database(), Some(database));
    url.into()
}

#[test]
fn explicit_fixture_base_rejects_ambient_server_selection() {
    for base in [
        "postgresql:///postgres?sslmode=disable",
        "postgresql://postgres@127.0.0.1/postgres",
        "postgresql://postgres@%2Ftmp%2Fpg:5432/postgres",
    ] {
        assert!(explicit_fixture_base(base).is_err(), "{base} was accepted");
    }
    assert!(explicit_fixture_base("postgresql://postgres@127.0.0.1:5432/postgres").is_ok());
}

#[test]
fn fixture_database_url_targets_the_named_database() {
    for base in [
        "postgresql://postgres:postgres@127.0.0.1:5432",
        "postgresql://postgres:postgres@127.0.0.1:5432/postgres?application_name=ci",
        "postgresql://postgres:postgres@127.0.0.1:5432/?dbname=postgres&sslmode=disable",
    ] {
        let url = fixture_database_url(&url::Url::parse(base).expect("base parses"), "smoke_db");
        assert!(url.contains("/smoke_db"), "{base} -> {url}");
        assert!(!url.contains("dbname"), "{base} -> {url}");
    }
}

impl TestServer {
    fn start(database: SmokeDatabase) -> Self {
        let port = get_free_port();
        let temp_dir = tempfile::tempdir().expect("server temp dir").keep();
        let data_dir = temp_dir.join("data");
        std::fs::create_dir_all(&data_dir).expect("failed to create data dir");

        let config_path = temp_dir.join("agentdesk.yaml");
        let config_content = format!(
            r#"server:
  port: {port}
  host: "127.0.0.1"
discord: {{}}
agents: []
github:
  repos: []
  sync_interval_minutes: 0
data:
  dir: "{data}"
database:
  enabled: true
"#,
            port = port,
            data = data_dir.display(),
        );
        std::fs::write(&config_path, &config_content).expect("failed to write test config");

        let binary = env!("CARGO_BIN_EXE_agentdesk");
        let child = Command::new(binary)
            .env("AGENTDESK_CONFIG", &config_path)
            .env("AGENTDESK_ROOT_DIR", &temp_dir)
            .env("DATABASE_URL", &database.url)
            .env("RUST_LOG", "agentdesk=warn")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to start agentdesk binary");

        Self {
            child: Mutex::new(child),
            port,
            temp_dir,
            database,
        }
    }

    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn api_url(&self, path: &str) -> String {
        format!("{}/api{}", self.base_url(), path)
    }

    async fn wait_ready(&self) {
        let client = Client::new();
        let url = self.api_url("/health");

        for _ in 0..300 {
            if let Some(failure) = self.startup_failure_context() {
                panic!("{failure}");
            }
            match client.get(&url).send().await {
                Ok(resp) if resp.status().is_success() => return,
                _ => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
        if let Some(failure) = self.startup_failure_context() {
            panic!("{failure}");
        }
        panic!(
            "server did not become ready within 30 seconds on port {}",
            self.port
        );
    }

    fn startup_failure_context(&self) -> Option<String> {
        let mut child = self
            .child
            .lock()
            .expect("failed to lock shared smoke-test child");
        match child.try_wait() {
            Ok(Some(status)) => {
                let stdout = read_child_pipe(&mut child.stdout);
                let stderr = read_child_pipe(&mut child.stderr);
                Some(format!(
                    "agentdesk exited before becoming ready on port {} with status {status}\nstdout:\n{}\nstderr:\n{}",
                    self.port,
                    truncate_output(&stdout),
                    truncate_output(&stderr),
                ))
            }
            Ok(None) => None,
            Err(error) => Some(format!(
                "failed to poll shared smoke-test server on port {}: {error}",
                self.port
            )),
        }
    }
}

static SHARED_SERVER: OnceLock<TestServer> = OnceLock::new();
static SHARED_SERVER_STARTS: AtomicUsize = AtomicUsize::new(0);
static RESOURCE_COUNTER: AtomicUsize = AtomicUsize::new(0);
static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

extern "C" fn cleanup_shared_server() {
    if let Some(server) = SHARED_SERVER.get() {
        if let Ok(mut child) = server.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
        server.database.drop_database();
        let _ = std::fs::remove_dir_all(&server.temp_dir);
    }
    if let Some(template) = TEMPLATE.get() {
        template.drop_database();
    }
}

fn next_resource_id() -> usize {
    RESOURCE_COUNTER.fetch_add(1, Ordering::SeqCst)
}

fn next_resource_name(prefix: &str) -> String {
    format!("{prefix}-{}", next_resource_id())
}

fn next_channel_id() -> String {
    format!("12345678{:010}", next_resource_id())
}

pub(super) fn get_free_port() -> u16 {
    const START: usize = 20000;
    const COUNT: usize = 32000 - START;
    static NEXT: AtomicUsize = AtomicUsize::new(0);

    for _ in 0..COUNT {
        let port = (START + NEXT.fetch_add(1, Ordering::Relaxed) % COUNT) as u16;
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    panic!("no free smoke test port in 20000..32000")
}

#[test]
fn get_free_port_returns_distinct_non_ephemeral_ports() {
    let mut ports = std::collections::HashSet::new();
    for _ in 0..32 {
        let port = get_free_port();
        assert!((20000..32000).contains(&port), "unexpected port {port}");
        assert!(ports.insert(port), "reused port {port}");
    }
}

fn read_child_pipe(pipe: &mut Option<impl Read>) -> String {
    let mut output = String::new();
    if let Some(pipe) = pipe.as_mut() {
        let _ = pipe.read_to_string(&mut output);
    }
    output
}

fn truncate_output(output: &str) -> String {
    const MAX_CHARS: usize = 2_000;
    let truncated: String = output.chars().take(MAX_CHARS).collect();
    if output.chars().count() > MAX_CHARS {
        format!("{truncated}\n...[truncated]")
    } else if truncated.is_empty() {
        "<empty>".to_string()
    } else {
        truncated
    }
}

struct TestContext {
    _guard: tokio::sync::MutexGuard<'static, ()>,
    client: Client,
    server: &'static TestServer,
    prefix: String,
}

impl TestContext {
    async fn new(prefix: &str) -> Self {
        let guard = TEST_LOCK.lock().await;
        let server = SHARED_SERVER.get_or_init(|| {
            SHARED_SERVER_STARTS.fetch_add(1, Ordering::SeqCst);
            TestServer::start(SmokeDatabase::create(false))
        });
        server.wait_ready().await;
        assert_eq!(
            SHARED_SERVER_STARTS.load(Ordering::SeqCst),
            1,
            "shared smoke-test server should start exactly once"
        );

        Self {
            _guard: guard,
            client: Client::new(),
            server,
            prefix: next_resource_name(prefix),
        }
    }

    fn title(&self, suffix: &str) -> String {
        format!("{} {suffix}", self.prefix)
    }
}

async fn json_response(resp: reqwest::Response) -> (StatusCode, Value) {
    let status = resp.status();
    let body = resp.json().await.unwrap_or_else(|_| json!({}));
    (status, body)
}

async fn list_agents(ctx: &TestContext) -> Vec<Value> {
    let (status, body) = json_response(
        ctx.client
            .get(ctx.server.api_url("/agents"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    body["agents"].as_array().unwrap().clone()
}

async fn get_agent(ctx: &TestContext, agent_id: &str) -> (StatusCode, Value) {
    json_response(
        ctx.client
            .get(ctx.server.api_url(&format!("/agents/{agent_id}")))
            .send()
            .await
            .unwrap(),
    )
    .await
}

async fn create_agent(ctx: &TestContext, label: &str) -> String {
    let agent_id = format!("{}-{label}-agent", ctx.prefix);
    let (status, body) = json_response(
        ctx.client
            .post(ctx.server.api_url("/agents"))
            .json(&json!({
                "id": agent_id,
                "name": format!("{} {label}", ctx.prefix),
                "provider": "claude",
                "discord_channel_id": next_channel_id(),
            }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(
        status.is_success(),
        "create agent should succeed: {status} {body}"
    );
    agent_id
}

async fn update_agent_name(ctx: &TestContext, agent_id: &str, name: &str) {
    let (status, body) = json_response(
        ctx.client
            .patch(ctx.server.api_url(&format!("/agents/{agent_id}")))
            .json(&json!({ "name": name }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(
        status.is_success(),
        "update agent should succeed: {status} {body}"
    );
}

async fn delete_agent(ctx: &TestContext, agent_id: &str) -> (StatusCode, Value) {
    json_response(
        ctx.client
            .delete(ctx.server.api_url(&format!("/agents/{agent_id}")))
            .send()
            .await
            .unwrap(),
    )
    .await
}

async fn get_settings(ctx: &TestContext) -> (StatusCode, Value) {
    json_response(
        ctx.client
            .get(ctx.server.api_url("/settings"))
            .send()
            .await
            .unwrap(),
    )
    .await
}

async fn put_settings(ctx: &TestContext, body: Value) {
    let (status, response_body) = json_response(
        ctx.client
            .put(ctx.server.api_url("/settings"))
            .json(&body)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(
        status.is_success(),
        "put settings should succeed: {status} {response_body}"
    );
}

async fn get_stats(ctx: &TestContext) -> (StatusCode, Value) {
    json_response(
        ctx.client
            .get(ctx.server.api_url("/stats"))
            .send()
            .await
            .unwrap(),
    )
    .await
}

fn find_by_id<'a>(items: &'a [Value], id: &str) -> Option<&'a Value> {
    items
        .iter()
        .find(|item| item["id"].as_str().is_some_and(|value| value == id))
}

#[tokio::test]
#[cfg_attr(
    target_os = "windows",
    ignore = "server startup unreliable on Windows CI"
)]
async fn smoke_health_and_agents_pg() {
    let ctx = TestContext::new("smoke-health-and-agents").await;

    let (status, body) = json_response(
        ctx.client
            .get(ctx.server.api_url("/health"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "health check should return 200");
    assert_eq!(body["ok"], true);
    assert_eq!(body["db"], true);

    let agent_id = format!("{}-primary-agent", ctx.prefix);
    let agents = list_agents(&ctx).await;
    assert!(
        find_by_id(&agents, &agent_id).is_none(),
        "shared server should not already contain this test's agent"
    );

    let created_agent_id = create_agent(&ctx, "primary").await;
    assert_eq!(created_agent_id, agent_id);

    let agents = list_agents(&ctx).await;
    let agent = find_by_id(&agents, &agent_id).expect("created agent should be listed");
    assert_eq!(agent["name"], format!("{} primary", ctx.prefix));

    let (status, body) = get_agent(&ctx, &agent_id).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["agent"]["id"], agent_id);

    let updated_name = format!("{} updated", ctx.prefix);
    update_agent_name(&ctx, &agent_id, &updated_name).await;

    let (status, body) = get_agent(&ctx, &agent_id).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["agent"]["name"], updated_name);

    let (status, body) = get_agent(&ctx, "nonexistent-id").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        body.get("error").is_some(),
        "non-existent agent should have error field"
    );

    let (status, body) = delete_agent(&ctx, &agent_id).await;
    assert!(
        status.is_success(),
        "agent cleanup should succeed: {status} {body}"
    );

    let agents = list_agents(&ctx).await;
    assert!(
        find_by_id(&agents, &agent_id).is_none(),
        "agent should be removed after cleanup"
    );
}

#[tokio::test]
#[cfg_attr(
    target_os = "windows",
    ignore = "server startup unreliable on Windows CI"
)]
async fn smoke_settings_and_errors_pg() {
    let ctx = TestContext::new("smoke-settings-and-errors").await;

    let (status, original_settings) = get_settings(&ctx).await;
    assert_eq!(status, StatusCode::OK);

    let settings_body = json!({
        "theme": "dark",
        "language": "ko",
        "smoke_test_run": ctx.prefix,
    });
    put_settings(&ctx, settings_body.clone()).await;

    let (status, body) = get_settings(&ctx).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, settings_body);

    let (status, _) = get_stats(&ctx).await;
    assert_eq!(status, StatusCode::OK);

    let agent_id = create_agent(&ctx, "cleanup").await;
    let (status, body) = delete_agent(&ctx, &agent_id).await;
    assert!(
        status.is_success(),
        "agent cleanup should succeed for an unreferenced smoke-test agent: {status} {body}"
    );

    let agents = list_agents(&ctx).await;
    assert!(
        find_by_id(&agents, &agent_id).is_none(),
        "cleanup agent should be removed"
    );

    put_settings(&ctx, original_settings).await;
}

#[cfg(target_os = "linux")]
mod fake_discord {
    use super::*;
    use crate::scenario::{FAKE_E2E_OUTER_CAP as WAIT_CAP, Scenario, executable};
    use adk_test_support::test_support::wait::await_within;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_mailbox_parts_survive_restart_pg() {
        await_within(
            async {
                tokio::join!(
                    mailbox_scenario(Some("term")),
                    mailbox_scenario(Some("kill"))
                );
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_pickle_receipt_and_expiry_pg() {
        await_within(mailbox_scenario(None), WAIT_CAP).await;
    }

    async fn mailbox_scenario(restart: Option<&str>) {
        use crate::discord_mock::{BOT_ID, CHANNEL_ID, GUILD_ID, HeldResponse};
        use adk_runtime::utils::secret_file::write_secret_file;
        use axum::{Json, Router, http::Method, routing::post};
        use tokio::sync::mpsc;

        let channel = CHANNEL_ID + 10;
        let bot = BOT_ID + 4;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let register = listener.local_addr().unwrap();
        let replies = format!("127.0.0.1:{}", get_free_port());
        let (tx, mut requests) = mpsc::unbounded_channel();
        let app = Router::new().route(
            "/requests",
            post(move |Json(wake): Json<Value>| async move {
                tx.send(wake).unwrap();
                StatusCode::ACCEPTED
            }),
        );
        let driver = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (slot, service) = restart.map_or(("pickle", "pickle"), |_| ("mailbox", "dot"));
        let mut t = Scenario::configured("mailbox-restart", "claude", None, |cfg| {
            cfg["discord"]["bots"][slot] = json!({});
            cfg["remote_agents"] = json!({
                "bindings":[{"channel_id":channel,"ingress_bot_user_id":BOT_ID,"reply_bot":slot,"service":service}],
                "publication":restart.map(|_| json!({"channel_id":channel,"guild_id":GUILD_ID,"reply_bot_user_id":bot})),
                "mailbox":{"home_node":"single-node","register":register,"replies":replies}
            });
        }).await;
        let dir = t.root.path().join("credential");
        let token = uuid::Uuid::new_v4().to_string();
        let key = dir.join(format!("{slot}_bot_token"));
        write_secret_file(&key, "fake-mailbox").unwrap();
        if restart.is_some() {
            write_secret_file(&dir.join("mailbox_publish_token"), &token).unwrap();
        }
        let client = Client::builder()
            .no_proxy()
            .pool_max_idle_per_host(0)
            .build()
            .unwrap();
        t.restart().await;
        let Some(stop) = restart else {
            std::fs::remove_file(key).unwrap();
            let receipt = "10분마다). 받는 곳: queue-bot";
            let history = &t.mock.history;
            let find = |text: &str| {
                history
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|m| {
                        m["channel_id"] == channel.to_string()
                            && m["author"]["bot"] == true
                            && crate::discord_mock::message_text(m).contains(text)
                    })
                    .map(|m| m["id"].clone())
            };
            t.send_to(channel, "first question");
            let first = requests.recv().await.unwrap();
            assert_eq!(first["text"], "first question");
            t.until("pickup receipt", || find(receipt).is_some()).await;
            let id = find(receipt).unwrap();
            let reply = async |kind: &str, text: &str| {
                let response = client.post(format!("http://{replies}/replies"))
                    .json(&json!({"request_id":first["request_id"],"service":service,"kind":kind,"text":text}))
                    .send().await.unwrap();
                assert_eq!(response.status(), StatusCode::NO_CONTENT);
            };
            reply("pickle_progress", "collected").await;
            t.until("same receipt edited", || {
                find("가져갔어요").as_ref() == Some(&id)
            })
            .await;
            assert_eq!(t.mock.visible_texts(channel).len(), 1);
            reply("pickle_final", "first answer").await;
            t.until("pickup answer", || find("first answer").is_some())
                .await;
            t.send_to(channel, "second question");
            let second = requests.recv().await.unwrap();
            assert_eq!(second["text"], "second question");
            t.until("uncollected receipt", || find(receipt).is_some())
                .await;
            let pool = sqlx::PgPool::connect(&t.database.url).await.unwrap();
            sqlx::query(
                "UPDATE remote_agent_requests SET accepted_at=accepted_at-interval '41 minutes',
                deadline_at=deadline_at-interval '41 minutes' WHERE request_id=$1::text::uuid
                RETURNING pg_notify('adk_cluster_intake',json_build_array($2::text,'')::text)",
            )
            .bind(second["request_id"].as_str().unwrap())
            .bind(adk_runtime::services::remote_agent_mailbox::WAKE_TARGET)
            .fetch_one(&pool)
            .await
            .unwrap();
            t.until("pickup expired", || {
                find("확인하러 오지 않아 전하지 못했어요").is_some()
            })
            .await;
            t.drain().await;
            driver.abort();
            return;
        };
        let mut cases = Vec::new();
        for kind in ["P", "R"] {
            for (cut, method, visible) in [
                ("before", Method::GET, 0),
                ("unconfirmed", Method::POST, 2),
                ("confirmed", Method::GET, 2),
            ] {
                let tag = format!("{kind}{}-", cases.len());
                let body = (1..=160)
                    .map(|i| format!("{tag}{i:03} {}\n", "가".repeat(42)))
                    .collect::<String>();
                assert_eq!(body.encode_utf16().count(), 8000);
                *t.mock.hold_response.lock().unwrap() = Some(HeldResponse {
                    channel,
                    bot,
                    method,
                    last_post: (visible > 0).then(|| format!("{tag}031")),
                });
                let send = if kind == "P" {
                    client
                        .post(format!("http://{replies}/publish"))
                        .bearer_auth(&token)
                        .json(&json!({"publication_id":uuid::Uuid::new_v4(),"text":body}))
                } else {
                    t.send_to(channel, &tag);
                    let wake = await_within(requests.recv(), Duration::from_secs(10))
                        .await
                        .unwrap();
                    assert_eq!(wake["text"], tag);
                    client
                        .post(format!("http://{replies}/replies"))
                        .json(&json!({"request_id":wake["request_id"],"kind":"final","text":body}))
                };
                assert_eq!(send.send().await.unwrap().status(), StatusCode::NO_CONTENT);
                await_within(t.mock.note_held.notified(), Duration::from_secs(15)).await;
                let interrupted = Instant::now();
                let prefix = t
                    .mock
                    .visible_texts(channel)
                    .into_iter()
                    .filter(|s| s.contains(&tag))
                    .count();
                assert_eq!(prefix, visible, "{stop} {kind} {cut}");
                eprintln!("mailbox stop={stop} kind={kind} cut={cut} visible={prefix}");
                cases.push((tag, body, cut, interrupted));
                if stop == "term" {
                    t.drain().await;
                }
                t.restart().await;
                t.mock.release_held_note.notify_waiters();
            }
        }
        t.until("all mailbox tails", || {
            let texts = t.mock.visible_texts(channel);
            cases
                .iter()
                .all(|(tag, _, _, _)| texts.iter().any(|s| s.contains(&format!("{tag}160"))))
        })
        .await;
        t.drain().await;
        driver.abort();
        let texts = t.mock.visible_texts(channel);
        let posts = t.mock.channel_posts.lock().unwrap();
        for (tag, body, cut, interrupted) in cases {
            let parts: Vec<_> = texts
                .iter()
                .filter(|s| s.contains(&tag))
                .map(|s| s.trim_matches(['\u{200b}', '\u{200c}']))
                .collect();
            let actual = parts.concat();
            let numbers: Vec<_> = actual
                .lines()
                .map(|line| line[3..6].parse::<usize>().unwrap())
                .collect();
            let missing = (1..=160).filter(|i| !numbers.contains(i)).count();
            let extra = numbers.len() + missing - 160;
            let ordered = numbers.iter().copied().eq(1..=160);
            let attempts = posts
                .iter()
                .filter(|(id, s)| *id == channel && s.contains(&tag))
                .count();
            eprintln!(
                "mailbox {stop} {tag} {cut} parts={} lines={} missing={missing} extra={extra} ordered={ordered} posts={attempts} observed_after={:?}",
                parts.len(),
                numbers.len(),
                interrupted.elapsed()
            );
            assert_eq!((parts.len(), missing, extra, ordered), (6, 0, 0, true));
            assert_eq!(actual, body);
        }
        assert_eq!(texts.len(), 36);
        t.assert_handled();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn scheduled_prompt_starts_a_missing_session_and_delivers_once_pg() {
        await_within(Scenario::scheduled_prompt(true), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn scheduled_prompt_reuses_the_live_session_once_pg() {
        await_within(Scenario::scheduled_prompt(false), WAIT_CAP).await;
    }

    async fn relay_thread_body(body: &str, lose_tail: bool) -> Vec<(Vec<String>, bool)> {
        use crate::discord_mock::{self, BOT_ID, CHANNEL_ID, DiscordMockState};
        use adk_chat::services::chat::outbound::answer_port::GatewayPort;
        use adk_runtime::services::tui_o::{
            shadow::{CapturedRecord, ShadowProvider},
            store::ledger::PieceOutcome,
            writer::{
                deliver::{ChannelWriter, Step},
                pieces::{Derived, UnitDeriver},
                test_support::Harness,
            },
        };
        use std::sync::Arc;

        let thread = CHANNEL_ID + 20;
        let mut results = Vec::new();
        for (provider, token, bot, record) in [
            (
                ShadowProvider::Claude,
                "fake-claude",
                BOT_ID,
                json!({"type":"assistant","uuid":"a","apiBlockIndex":0,"message":{"id":"reply","content":[{"type":"text","text":body}]}}),
            ),
            (
                ShadowProvider::Codex,
                "fake-codex",
                BOT_ID + 1,
                json!({"type":"response_item","payload":{"type":"message","role":"assistant","id":"reply","content":[{"type":"output_text","text":body}]}}),
            ),
        ] {
            let mock = DiscordMockState::new();
            mock.add_thread(thread, CHANNEL_ID);
            *mock.events.lock().unwrap() = Some(tempfile::tempfile().unwrap());
            let (origin, _, server) = discord_mock::start(mock.clone()).await;
            let http = serenity::http::HttpBuilder::new(token)
                .proxy(origin)
                .ratelimiter_disabled(true)
                .build();
            let port = GatewayPort::new(Arc::new(http), bot)
                .with_settlement_look_delays(Duration::ZERO, Duration::ZERO);
            let h = Harness::build_channel(thread, |_| Vec::new());
            h.gate.acquired();
            let mut writer =
                ChannelWriter::new(h.channel(), h.gate, Arc::new(port), h.lease, h.alarms);
            let line = serde_json::to_vec(&record).unwrap();
            let work = UnitDeriver::new(thread, provider).derive(&CapturedRecord {
                start: 0,
                end: line.len() as u64 + 1,
                line,
            });
            assert!(!work.is_empty());
            if lose_tail {
                let [Derived::Piece(_), Derived::Piece(tail)] = work.as_slice() else {
                    panic!("expected split reply")
                };
                assert!(tail.payload.starts_with("  - "));
                *mock.unconfirmed_write.lock().unwrap() = Some((thread, tail.payload.clone()));
            }
            for item in &work {
                assert_eq!(writer.deliver(item).await, Step::Done);
            }
            assert!(mock.unconfirmed_write.lock().unwrap().is_none());
            assert!(mock.unhandled.lock().unwrap().is_empty());
            let ledger = writer.store().ledger();
            let settled = work.iter().all(|item| match item {
                Derived::Piece(piece) => ledger
                    .latest_piece(&piece.unit_key, piece.index)
                    .is_some_and(|(_, p)| matches!(p.outcome, Some(PieceOutcome::Posted(_)))),
                Derived::Excluded { unit_key, .. } => ledger.excluded(unit_key).is_some(),
                _ => false,
            });
            results.push((mock.visible_texts(thread), settled));
            server.abort();
        }
        results
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_restart_clear_after_native_receipt_pg() {
        await_within(Scenario::clear_after_receipt("claude", false), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_codex_restart_clear_native_held_pg() {
        await_within(Scenario::clear_after_receipt("codex", false), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_codex_restart_http_clear_native_held_pg() {
        await_within(Scenario::clear_after_receipt("codex", true), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_codex_clear_settled_native_held_pg() {
        await_within(Scenario::clear_settled_native_held(), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn i9935_clear_restarts_blocked_writer_pg() {
        await_within(Scenario::clear_rejected(false), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn i9935_clear_survives_ledger_replay_pg() {
        await_within(Scenario::clear_rejected(true), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_hc_clear_preserves_reference_and_rotates_session_pg() {
        for provider in ["claude", "codex"] {
            await_within(Scenario::clear_and_turn(provider), WAIT_CAP).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_failed_clear_preserves_idle_and_checkmark_pg() {
        await_within(Scenario::failed_clear_then_completion(), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_claude_rowless_clear_within_five_seconds_and_stop_pg() {
        await_within(Scenario::clear_active_turn("claude", false), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_codex_rowless_clear_and_stop_pg() {
        await_within(Scenario::clear_active_turn("codex", false), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_thread_rowless_clear_and_stop_pg() {
        await_within(Scenario::clear_active_turn("claude", true), WAIT_CAP).await;
    }

    #[tokio::test]
    async fn i9743_split_reply_recovers_lost_tail_once() {
        let (first, last) = ("a".repeat(1980), "b".repeat(30));
        let body = format!("{first}\n\n  - {last}");
        let results = await_within(relay_thread_body(&body, true), WAIT_CAP).await;
        let expected = vec![first, format!("- {last}")];
        for (visible, posted) in results {
            assert_eq!(visible, expected);
            assert!(posted, "lost tail was not confirmed from Discord history");
        }
    }

    #[tokio::test]
    async fn i9743_thread_suppresses_six_newlines_then_no_reply() {
        let results =
            await_within(relay_thread_body("\n\n\n\n\n\nNO_REPLY", false), WAIT_CAP).await;
        assert_eq!(results, [(Vec::<String>::new(), true), (vec![], true)]);
    }

    #[tokio::test]
    async fn fake_discord_boundary_deleted_reply_is_no_longer_visible() {
        use crate::discord_mock::{self, CHANNEL_ID, DiscordMockState};
        let mock = DiscordMockState::new();
        *mock.events.lock().unwrap() = Some(tempfile::tempfile().unwrap());
        let (origin, _, _server) = discord_mock::start(mock.clone()).await;
        let url = format!("{origin}/api/v10/channels/{CHANNEL_ID}/messages");
        let client = Client::builder().no_proxy().build().unwrap();
        let post: Value = client
            .post(&url)
            .header("authorization", "Bot fake-claude")
            .json(&json!({"content":"answer9379\n-# ✅ done"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(mock.visible_texts(CHANNEL_ID), ["answer9379\n-# ✅ done"]);
        client
            .delete(format!("{url}/{}", post["id"].as_str().unwrap()))
            .header("authorization", "Bot fake-claude")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert!(mock.visible_texts(CHANNEL_ID).is_empty());
    }

    #[tokio::test]
    async fn fake_discord_boundary_rejects_unregistered_requests_and_sessions() {
        use crate::discord_mock::{self, CHANNEL_ID, DiscordMockState};
        use futures::{SinkExt, StreamExt};
        async fn exchange(url: &str, frame: String) -> Option<Value> {
            let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
            let hello = ws.next().await.unwrap().unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(hello.to_text().unwrap()).unwrap()["op"],
                10
            );
            ws.send(frame.into()).await.unwrap();
            let reply = ws.next().await?.ok()?;
            if reply.is_close() {
                return None;
            }
            Some(serde_json::from_str(reply.to_text().unwrap()).unwrap())
        }
        await_within(
            async {
                let mock = DiscordMockState::new();
                *mock.events.lock().unwrap() = Some(tempfile::tempfile().unwrap());
                let (origin, gateway, _server) = discord_mock::start(mock.clone()).await;
                let client = Client::builder().no_proxy().build().unwrap();
                let post = client
                    .post(format!("{origin}/api/v10/channels/{CHANNEL_ID}/messages"))
                    .json(&json!({"content":"unauthorized"}))
                    .send()
                    .await
                    .unwrap();
                let bad_method = client
                    .post(format!("{origin}/gateway"))
                    .send()
                    .await
                    .unwrap();
                let ready = exchange(
                    &gateway,
                    json!({"op":2,"d":{"token":"fake-claude"}}).to_string(),
                )
                .await
                .unwrap();
                let session = ready["d"]["session_id"].as_str().unwrap();
                let mut accepted = Vec::new();
                for frame in [
                    json!({"op":2,"d":{"token":"unknown"}}).to_string(),
                    json!({"op":2,"d":{}}).to_string(),
                    json!({"op":6,"d":{"token":"fake-codex","session_id":session,"seq":1}})
                        .to_string(),
                    json!({"op":6,"d":{"token":"fake-claude","session_id":"unknown","seq":1}})
                        .to_string(),
                    "{".to_owned(),
                ] {
                    if exchange(&gateway, frame.clone()).await.is_some() {
                        accepted.push(frame);
                    }
                }
                let evidence = mock.unhandled.lock().unwrap().clone();
                assert!(
                    post.status() == StatusCode::UNAUTHORIZED
                        && bad_method.status().is_client_error()
                        && accepted.is_empty()
                        && [
                            "POST /api/v10/channels/",
                            "POST /gateway",
                            "IDENTIFY",
                            "RESUME",
                            "malformed"
                        ]
                        .iter()
                        .all(|kind| evidence.iter().any(|event| event.contains(kind))),
                    "POST {} /gateway {} accepted={accepted:?} evidence={evidence:?}",
                    post.status(),
                    bad_method.status()
                );
            },
            WAIT_CAP,
        )
        .await;
    }

    #[test]
    fn fake_discord_rejects_invalid_override_before_boot() {
        let root = tempfile::tempdir().unwrap();
        for args in [vec![], vec!["dcserver"]] {
            for value in [
                "https://example.com/api/v10",
                "http://192.0.2.17:8080",
                "127.0.0.1:8000",
                "https://localhost:443",
                "http://secret@127.0.0.1:1234",
                "http://localhost",
                "http://[::1]:8080/bad",
                "http://127.0.0.1:123/api/v10?secret",
            ] {
                let out = Command::new(executable())
                    .args(&args)
                    .env_clear()
                    .current_dir(root.path())
                    .env("HOME", root.path())
                    .env("AGENTDESK_DISCORD_API_BASE_URL", value)
                    .env("AGENTDESK_ROOT_DIR", root.path())
                    .env("AGENTDESK_CONFIG", root.path().join("absent.yaml"))
                    .output()
                    .unwrap();
                let err = String::from_utf8_lossy(&out.stderr);
                assert!(
                    !out.status.success()
                        && err.contains("AGENTDESK_DISCORD_API_BASE_URL rejected"),
                    "{err}"
                );
                assert!(
                    !err.contains("secret")
                        && !String::from_utf8_lossy(&out.stdout).contains("secret")
                );
            }
        }
        for value in ["", "  "] {
            let out = Command::new(executable())
                .arg("--version")
                .env_clear()
                .current_dir(root.path())
                .env("HOME", root.path())
                .env("AGENTDESK_DISCORD_API_BASE_URL", value)
                .env("AGENTDESK_ROOT_DIR", root.path())
                .env("AGENTDESK_CONFIG", root.path().join("absent.yaml"))
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    #[tokio::test]
    async fn fake_discord_rejects_external_gateway_and_lookup_failure_pg() {
        await_within(
            async {
                for (name, reply) in [
                    ("external", json!({"url":"ws://192.0.2.1:1234/gateway"})),
                    ("failed", Value::Null),
                ] {
                    let test = Scenario::new(name).await;
                    test.rejected_gateway(reply).await;
                    test.assert_handled();
                }
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_claude_upgrade_mid_turn_delivers_once_pg() {
        claude_upgrade_mid_turn("upgrade").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_claude_upgrade_mid_turn_new_thread_pg() {
        claude_upgrade_mid_turn("upgrade-thread").await;
    }

    async fn claude_upgrade_mid_turn(name: &str) {
        await_within(
            async {
                let mut test = Scenario::start_with(
                    "claude",
                    name,
                    json!({"steps":{"before-upgrade":{"answer":"upgrade-finished","events":["user",{"hook":"UserPromptSubmit"},{"stream":"upgrade-started"},{"wait":"release"},"answer",{"hook":"Stop"},"ready"]},"after-upgrade":{"answer":"after-ok8118"}}}),
                    executable().with_file_name("previous").join("agentdesk"),
                )
                .await;
                let event = test.send("before-upgrade");
                test.visible("upgrade-started").await;
                test.drain_and_upgrade().await;
                test.release();
                test.visible("upgrade-finished").await;
                test.until("turn summary", || test.summaries() > 0).await;
                test.assert_inputs(&["before-upgrade"]);
                assert_eq!(test.count("upgrade-started"), 1);
                assert_eq!(test.count("upgrade-finished"), 1);
                assert_eq!(test.summaries(), 1);
                test.upgrade_completed(&event).await;
                if name == "upgrade-thread" {
                    let next = test.send("after-upgrade");
                    test.visible("after-ok8118").await;
                    test.completed(&next).await;
                    test.assert_inputs(&["before-upgrade", "after-upgrade"]);
                    assert_eq!(test.count("after-ok8118"), 1);
                }
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_restart_joins_user_input_before_claude_finishes_pg() {
        await_within(
            async {
                let mut t = Scenario::start(
                    "restart-join",
                    json!({"first8705":{"answer":"finished8705","events":["user",{"hook":"UserPromptSubmit"},{"stream":"working8705"},"join",{"wait":"release"},"answer",{"hook":"Stop"},"ready"]}}),
                )
                .await;
                let first = t.send("first8705");
                t.visible("working8705").await;
                let pid = t.receipts("inputs")[0]["pid"].clone();
                t.drain().await;
                t.restart().await;
                let stream: Value = serde_json::from_slice(
                    &std::fs::read(t.evidence.join("streaming.json")).unwrap(),
                )
                .unwrap();
                let turn = stream["turn"].as_str().unwrap();
                let user = t.send("user8705");
                t.until("user input on original turn", || {
                    t.receipts("inputs").iter().any(|input| {
                        input["pid"] == pid
                            && input["turn"] == turn
                            && input["prompt"].as_str().unwrap().contains("user8705")
                    })
                })
                .await;
                t.assert_injection_delay(&user, "user8705");
                t.release();
                t.visible("finished8705").await;
                t.upgrade_completed(&first).await;
                t.completed(&user).await;
                t.assert_inputs(&["first8705", "user8705"]);
                assert_eq!(t.count("finished8705"), 1);
                assert_eq!(t.count("successor_owned"), 0);
                assert_eq!(t.count("이 턴 출력 일부가 전달되지 않았을 수 있음"), 0);
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_hc_restart_mid_turn_joins_each_input_once_pg() {
        await_within(
            async {
                let markers = ["first9379", "second9379", "third9379"];
                let mut test = Scenario::start(
                    "restart",
                    json!({"first9379":{"answer":"finished9379","events":["user",{"hook":"UserPromptSubmit"},{"stream":"working9379"},"join",{"stream":"joined9379"},"join",{"wait":"release","modal":true},"answer",{"hook":"Stop"},"ready"]}}),
                )
                .await;
                let first = test.send(markers[0]);
                test.visible("working9379").await;
                let second = test.send(markers[1]);
                test.visible("joined9379").await;
                test.restart().await;
                let third = test.send(markers[2]);
                test.until("input joined after restart", || {
                    test.receipts("inputs").len() == markers.len()
                })
                .await;
                test.release();
                test.visible("finished9379").await;
                test.completed(&first).await;
                test.assert_inputs(&markers);
                test.assert_injection_delay(&second, markers[1]);
                test.assert_injection_delay(&third, markers[2]);
                for answer in ["working9379", "joined9379", "finished9379"] {
                    assert_eq!(test.count(answer), 1, "{answer}");
                }
                let holder = test.receipts("starts")[0]["ppid"].as_u64().unwrap();
                let process = std::path::PathBuf::from(format!("/proc/{holder}"));
                assert!(process.exists());
                drop(test);
                assert!(!process.exists(), "hc holder {holder} survived the scenario");
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_hc_restart_reuses_live_worktree_and_input_once_pg() {
        await_within(Scenario::restart_with_changed_worktree(), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_codex_hc_restart_mid_turn_delivers_once_and_drains_queued_inputs_pg() {
        await_within(
            async {
                let markers = ["first9379", "second9379", "third9379"];
                let mut test = Scenario::start_for("codex",
                    "restart",
                    json!({
                        "first9379":{"answer":"result-one9379","events":["user",{"hook":"UserPromptSubmit"},{"stream":"working9379","modal":true},{"wait":"release","modal":true},"answer",{"hook":"Stop"},"ready"]},
                        "second9379":{"answer":"result-two9379"},
                        "third9379":{"answer":"result-three9379"}
                    }),
                )
                .await;
                test.send(markers[0]);
                test.visible("working9379").await;
                for marker in &markers[1..] {
                    let event=test.send(marker);
                    test.queued(&event).await;
                }
                test.visible("글을 보관했어요. 작업 창에서 질문에 답하면 글을 자동으로 전달해요.").await;
                test.assert_inputs(&markers[..1]);
                test.restart().await;
                test.release();
                test.until("FIFO completion", || {
                    test.count("result-three9379") > 0 && test.summaries() == test.receipts("inputs").len()
                })
                .await;
                test.assert_inputs(&markers);
                for answer in ["working9379", "result-one9379", "result-two9379", "result-three9379"] {
                    assert_eq!(test.count(answer), 1, "{answer}");
                }
                assert_eq!(test.summaries(), test.receipts("inputs").len());
                test.assert_handled();
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_sigterm_keeps_queued_grant_until_restart_pg() {
        await_within(
            async {
                let first = "warm-shutdown8487";
                let next = "next-shutdown8487";
                let mut test = Scenario::start_for(
                    "codex",
                    "dialog",
                    json!({
                        "warm-shutdown8487":{"answer":"old-finished8487","events":["user",{"hook":"UserPromptSubmit"},{"stream":"working8487","modal":true},{"wait":"release","modal":true},"answer",{"hook":"Stop"},"ready"]},
                        "next-shutdown8487":{"answer":"new-finished8487"}
                    }),
                )
                .await;
                test.send(first);
                test.visible("working8487").await;
                let queued = test.send(next);
                test.queued(&queued).await;
                test.assert_inputs(&[first]);
                test.drain_releasing_held_input().await;
                test.assert_inputs(&[first]);
                assert!(test.reactions(&queued).contains("📬"));

                let restarted = chrono::Utc::now();
                test.restart().await;
                test.visible("new-finished8487").await;
                test.completed(&queued).await;
                test.assert_inputs(&[first, next]);
                let inputs = test.receipts("inputs");
                let sent: chrono::DateTime<chrono::Utc> =
                    serde_json::from_value(inputs[1]["at"].clone()).unwrap();
                assert!(sent >= restarted, "queue was granted before new dcserver");
                assert_eq!(test.count("new-finished8487"), 1);
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_codex_wake_watch_after_restart_joins_the_live_turn_once_pg() {
        await_within(
            async {
                let mut t = Scenario::start_for(
                    "codex",
                    "restart",
                    json!({
                        "first9747":{"answer":"finished9747","events":["user",{"hook":"UserPromptSubmit"},{"stream":"working9747"},"join",{"stream":"joined9747"},{"wait":"release","modal":true},"answer",{"hook":"Stop"},"ready"]},
                        "next9747":{"answer":"following9747"}
                    }),
                )
                .await;
                let first = t.send("first9747");
                t.visible("working9747").await;
                let live: Value = serde_json::from_slice(
                    &std::fs::read(t.evidence.join("streaming.json")).unwrap(),
                )
                .unwrap();
                t.drain().await;
                t.restart().await;
                t.wake_watch("wake9747", "restart-origin9747").await;
                t.visible("joined9747").await;
                t.assert_inputs(&["first9747", "wake9747"]);
                let inputs = t.receipts("inputs");
                assert_eq!(inputs[1]["pid"], inputs[0]["pid"]);
                assert_eq!(inputs[1]["turn"], live["turn"]);
                t.release();
                t.visible("finished9747").await;
                t.completed(&first).await;
                t.send("next9747");
                t.visible("following9747").await;
                t.assert_inputs(&["first9747", "wake9747", "next9747"]);
                for answer in ["working9747", "joined9747", "finished9747", "following9747"] {
                    assert_eq!(t.count(answer), 1, "{answer}");
                }
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_idle_first_http_input_after_restart_pg() {
        await_within(Scenario::idle_first_http_input(), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_background_9884_three_inputs_pg() {
        use std::fs;
        await_within(
            async {
                let t = Scenario::start(
                    "background9884",
                    json!({
                        "warm9884":{"answer":"ready9884","events":["user",{"hook":"UserPromptSubmit"},"answer",{"hook":"Stop"},"ready","background"]},
                        "next9884":{"answer":"fresh9884"}
                    }),
                )
                .await;
                let warm = t.send("warm9884");
                t.completed(&warm).await;
                let streaming = t.evidence.join("streaming.json");
                fs::write(t.evidence.join("background"), "").unwrap();
                t.until("provider opened background turn", || streaming.exists()).await;
                t.wake_watch("wake9884", "background9884").await;
                let turn: Value = serde_json::from_slice(&fs::read(streaming).unwrap()).unwrap();
                let mut markers = vec!["warm9884", "wake9884"];
                for marker in ["wake9884", "second9884", "third9884"] {
                    let event = (marker != "wake9884").then(|| t.send(marker));
                    t.until(marker, || {
                        t.receipts("inputs").iter().any(|input| {
                            input["turn"] == turn["turn"] && input["current"].as_str().unwrap().contains(marker)
                        })
                    }).await;
                    if let Some(event) = event {
                        t.assert_injection_delay(&event, marker);
                        markers.push(marker);
                    }
                }
                fs::write(t.evidence.join("finish-background"), "").unwrap();
                t.until("background stop", || t.evidence.join("idle.json").exists()).await;
                let next = t.send("next9884");
                t.visible("fresh9884").await;
                t.assert_injection_delay(&next, "next9884");
                markers.push("next9884");
                t.assert_inputs(&markers);
                assert_eq!(t.count("successor_owned"), 0);
            },
            WAIT_CAP,
        ).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_resume_and_busy_replay_deliver_once_pg() {
        resume_and_busy_replay_deliver_once("claude").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_codex_resume_and_busy_replay_deliver_once_pg() {
        resume_and_busy_replay_deliver_once("codex").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_codex_placed_clear_pg() {
        use adk_runtime::services::session_host::event_stream::FIRST_STATUS_WAIT;
        await_within(
            async {
                let mut t = Scenario::start_for("codex", "placed9636", json!({})).await;
                let original = t.send("original9636");
                adk_test_support::test_support::wait::poll_within(
                    async || {
                        t.assert_handled();
                        (t.count("글을 전달하지 못해 원문을 보관했어요") == 1)
                            .then_some(())
                            .ok_or_else(|| "missing non-delivery notice".to_string())
                    },
                    FIRST_STATUS_WAIT + Duration::from_secs(12),
                    "provider exited before accepting input",
                )
                .await
                .unwrap();
                t.restart().await;
                let notices: Vec<Value> = t
                    .mock
                    .history
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|m| {
                        crate::discord_mock::message_text(m)
                            .contains("글을 전달하지 못해 원문을 보관했어요")
                    })
                    .cloned()
                    .collect();
                assert_eq!(notices.len(), 1);
                let button = &notices[0]["components"][0]["components"][0];
                assert_eq!(button["label"], "다시 보내기");
                assert_eq!(
                    button["custom_id"],
                    format!("a2c:resend:{}", original["d"]["id"].as_str().unwrap())
                );
                t.send("!clear");
                t.visible("대화 세션을 초기화했어요.").await;
                assert!(t.receipts("inputs").is_empty());
            },
            WAIT_CAP + FIRST_STATUS_WAIT,
        )
        .await;
    }

    async fn resume_and_busy_replay_deliver_once(provider: &'static str) {
        let joins = provider == "claude";
        let mut events = vec![
            json!("user"),
            json!({"hook":"UserPromptSubmit"}),
            json!({"tool":{"duplicate":true}}),
        ];
        events.extend(if joins {
            vec![json!({"stream":"running"}), json!("join")]
        } else {
            vec![json!({"stream":"running","modal":true})]
        });
        events.extend([
            json!({"wait":"release","modal":true}),
            json!("answer"),
            json!({"hook":"Stop"}),
            json!("ready"),
        ]);
        let (answer, turns) = if joins {
            ("original9379", 1)
        } else {
            ("finished9379", 2)
        };
        await_within(
            async {
                let t = Scenario::start_for(
                    provider,
                    "duplicate",
                    json!({
                        "repeat9379":{"answer":"original9379","events":events},
                        "busy9379":{"answer":"finished9379"}
                    }),
                )
                .await;
                let event = t.send("repeat9379");
                t.mock.dispatch.send(event.clone()).unwrap();
                t.until("streaming", || t.evidence.join("streaming.json").is_file())
                    .await;
                t.mock.dispatch.send(json!({"op":7,"d":null})).unwrap();
                t.until("Gateway RESUMED", || t.mock.resumed.load(Ordering::SeqCst))
                    .await;
                t.mock.dispatch.send(event.clone()).unwrap();
                let busy = t.send("busy9379");
                t.mock.dispatch.send(busy.clone()).unwrap();
                if joins {
                    t.until("joined input", || t.receipts("inputs").len() == 2)
                        .await;
                } else {
                    t.queued(&busy).await;
                    t.assert_inputs(&["repeat9379"]);
                }
                t.release();
                t.visible(answer).await;
                t.until("every turn completed", || t.summaries() >= turns)
                    .await;
                t.completed(&event).await;
                t.assert_inputs(&["repeat9379", "busy9379"]);
                t.assert_injection_delay(&busy, "busy9379");
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_direct_injection_joins_with_only_plus_pg() {
        await_within(
            async {
                let t = Scenario::start(
                    "join9284",
                    json!({
                        "open9284":{"events":["user",{"hook":"UserPromptSubmit"},{"stream":"working9284"}]},
                        "follow9284":{"answer":"merged9284","events":["absorbed",{"stream":"joined9284"},{"wait":"release"},"answer",{"hook":"Stop"},"ready"]}
                    }),
                )
                .await;
                let first = t.send("open9284");
                t.visible("working9284").await;
                let follow = t.send("follow9284");
                t.joined_while_working(&follow, "follow9284").await;
                t.visible("joined9284").await;
                let id = follow["d"]["id"].as_str().unwrap();
                t.until("follow-up handoff", || {
                    t.runtime_log()
                        .lines()
                        .any(|line| line.contains("owner front handoff") && line.contains(id))
                })
                .await;
                t.until("only joined reaction", || {
                    t.reactions(&follow).into_iter().collect::<Vec<_>>() == ["➕"]
                })
                .await;
                let follow_id = id.parse::<u64>().unwrap();
                assert!(
                    !t.mock.queued.lock().unwrap().contains(&follow_id),
                    "direct injection must never receive 📬"
                );
                t.release();
                t.visible("merged9284").await;
                t.completed(&first).await;
                t.assert_inputs(&["open9284", "follow9284"]);
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_claude_approval_dialog_delivers_followup_once_pg() {
        await_within(
            async {
                let t = Scenario::start_for(
                    "claude",
                    "dialog",
                    json!({
                        "approved9379":{"answer":"started9379","events":["user",{"hook":"UserPromptSubmit"},"answer",{"hook":"Stop"},"dialog"]},
                        "pending9379":{"answer":"unblocked9379"}
                    }),
                )
                .await;
                t.send("approved9379");
                t.blocked().await;
                t.until("completed before dialog", || t.summaries() == 1)
                    .await;
                t.send("pending9379");
                t.visible("unblocked9379").await;
                t.assert_inputs(&["approved9379", "pending9379"]);
                assert_eq!(t.count("unblocked9379"), 1);
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_codex_approval_dialog_holds_followup_pg() {
        await_within(
            async {
                let t = Scenario::start_for(
                    "codex",
                    "dialog",
                    json!({
                        "approved9379":{"answer":"started9379","events":["user",{"hook":"UserPromptSubmit"},{"stream":"approval9379","modal":true},{"wait":"release","modal":true},"answer",{"hook":"Stop"},"ready"]},
                        "pending9379":{"answer":"unblocked9379"}
                    }),
                )
                .await;
                t.send("approved9379");
                t.blocked().await;
                let pending = t.send("pending9379");
                t.visible("글을 보관했어요. 작업 창에서 질문에 답하면 글을 자동으로 전달해요.").await;
                t.queued(&pending).await;
                t.assert_inputs(&["approved9379"]);
                t.release();
                t.visible("unblocked9379").await;
                t.assert_inputs(&["approved9379", "pending9379"]);
            },
            WAIT_CAP,
        )
        .await;
    }

    async fn restart_during_first_reply_post(provider: &'static str) {
        await_within(
            async {
                let mut events = vec![
                    json!("user"),
                    json!({"hook":"UserPromptSubmit"}),
                    json!({"answer":true,"wait_after_body":"release"}),
                    json!({"hook":"Stop"}),
                    json!("ready"),
                ];
                if provider == "claude" {
                    events.push(json!({"record":{"type":"system","subtype":"init"}}));
                }
                events.push(json!({"mark":"idle.json"}));
                let mut t = Scenario::start_for(
                    provider,
                    "midpost-restart",
                    json!({
                        "warm9997":{"answer":"first-body9997","events":events},
                        "next9997":{"answer":"next-body9997"}
                    }),
                )
                .await;
                t.mock.hold_next_note.store(true, Ordering::SeqCst);
                let warm = t.send("warm9997");
                t.until("first reply held before publication", || {
                    !t.mock.hold_next_note.load(Ordering::SeqCst)
                        && t.mock
                            .channel_posts
                            .lock()
                            .unwrap()
                            .iter()
                            .any(|(_, body)| body.contains("first-body9997"))
                })
                .await;
                assert!(!t.reactions(&warm).contains("✅"));
                t.release();
                t.until("idle provider", || t.evidence.join("idle.json").is_file())
                    .await;
                assert!(
                    t.mock
                        .visible_texts(crate::discord_mock::CHANNEL_ID)
                        .is_empty()
                );
                t.restart().await;
                let start = std::time::Instant::now();
                let next = t.send("next9997");
                t.visible("next-body9997").await;
                let delay = start.elapsed();
                eprintln!("midpost next reply {delay:?} provider={provider}");
                t.completed(&warm).await;
                t.completed(&next).await;
                t.until("reply summary", || t.summaries() > 0).await;
                t.assert_inputs(&["warm9997", "next9997"]);
                assert_eq!(
                    (t.count("first-body9997"), t.count("next-body9997")),
                    (1, 1),
                    "next reply took {delay:?}"
                );
                assert!(delay < Duration::from_secs(10), "next reply took {delay:?}");
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_restart_during_first_reply_post_pg() {
        restart_during_first_reply_post("claude").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_codex_restart_during_first_reply_post_pg() {
        restart_during_first_reply_post("codex").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_claude_idle_followup_after_restart_pg() {
        await_within(
            async {
                let mut t = Scenario::start(
                    "idle-restart",
                    json!({
                        "warm9379":{"answer":"warmed9379","events":["user",{"hook":"UserPromptSubmit"},"answer",{"hook":"Stop"},"ready",{"wait":"release"},{"record":{"type":"system","subtype":"init"}},{"mark":"idle.json"}]},
                        "next9379":{"answer":"recovered9379"}
                    }),
                )
                .await;
                let warm = t.send("warm9379");
                t.completed(&warm).await;
                t.visible("warmed9379").await;
                t.until("warm summary", || t.summaries() == 1).await;
                t.release();
                t.until("idle provider", || t.evidence.join("idle.json").is_file())
                    .await;
                t.restart().await;
                let next = t.send("next9379");
                t.visible("recovered9379").await;
                t.completed(&next).await;
                t.assert_inputs(&["warm9379", "next9379"]);
                t.assert_injection_delay(&next, "next9379");
                assert_eq!(t.count("recovered9379"), 1);
                assert_eq!(t.count("이 입력은"), 0);
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_codex_blank_pane_takes_the_next_input_pg() {
        await_within(
            async {
                let t = Scenario::start_for(
                    "codex",
                    "blank",
                    json!({
                        "warm9379":{"answer":"warmed9379","events":["user",{"hook":"UserPromptSubmit"},"answer",{"hook":"Stop"},"blank",{"mark":"blank.json"}]},
                        "next9379":{"answer":"recovered9379"}
                    }),
                )
                .await;
                t.send("warm9379");
                t.until("warm completion", || t.summaries() == 1).await;
                t.until("blank pane", || t.evidence.join("blank.json").is_file())
                    .await;
                let next = t.send("next9379");
                t.visible("recovered9379").await;
                t.completed(&next).await;
                t.assert_inputs(&["warm9379", "next9379"]);
                t.assert_injection_delay(&next, "next9379");
                assert_eq!(t.count("recovered9379"), 1);
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_first_input_after_writer_boot_pg() {
        for provider in ["claude", "codex"] {
            await_within(
                async {
                    let mut t = Scenario::start_for(provider, "first-drain-input", json!({
                    "warm9879":{"answer":"ready9879"}, "first9879":{"answer":"delivered9879"}
                })).await;
                    let warm = t.send("warm9879");
                    t.visible("ready9879").await;
                    t.completed(&warm).await;
                    let holds = t.root.path().join("runtime/herdr_input_holds");
                    t.until("warm completion", || {
                        t.summaries() == 1
                            && match std::fs::read_dir(&holds) {
                                Ok(mut entries) => entries.next().is_none(),
                                Err(error) => error.kind() == std::io::ErrorKind::NotFound,
                            }
                    })
                    .await;
                    t.restart_at_writer_boot().await;
                    let event = t.send("first9879");
                    t.visible("delivered9879").await;
                    t.upgrade_completed(&event).await;
                    t.assert_inputs(&["warm9879", "first9879"]);
                    assert_eq!(t.count("delivered9879"), 1);
                    assert_eq!(t.count("turn을 시작하지 않았습니다"), 0);
                },
                WAIT_CAP,
            )
            .await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_thread_reply_and_completion_pg() {
        await_within(Scenario::thread_smoke("claude", "thread"), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_hc_pending_child_recovers_inputs_pg() {
        await_within(Scenario::recover_pending_thread(), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_hc_parent_new_thread_claude_pg() {
        await_within(Scenario::hc_thread("claude", false), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_hc_bound_parent_thread_claude_pg() {
        await_within(Scenario::hc_thread("claude", true), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_hc_parent_cold_thread_http_start_claude_pg() {
        await_within(Scenario::cold_thread_http_start(), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_idle_channel_http_start_claude_pg() {
        await_within(Scenario::idle_channel_http_start(), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_idle_thread_after_new_session_claude_pg() {
        await_within(
            Scenario::discord_after_idle_new_session("new-thread"),
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_idle_channel_after_new_session_claude_pg() {
        await_within(
            Scenario::discord_after_idle_new_session("idle-channel"),
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_hc_parent_new_thread_codex_pg() {
        await_within(Scenario::hc_thread("codex", false), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_hc_bound_parent_thread_codex_pg() {
        await_within(Scenario::hc_thread("codex", true), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_hc_parent_new_thread_agy_pg() {
        await_within(
            Scenario::thread_smoke("antigravity", "new-thread"),
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_agy_thread_new_session_twice_pg() {
        await_within(Scenario::agy_thread_http_clear_twice(), WAIT_CAP).await;
    }

    async fn native_delivery_retires_held_input(provider: &'static str) {
        use crate::discord_mock::CHANNEL_ID;
        use adk_runtime::utils::discord::discord_token_hash;

        let t = Scenario::start_for(
            provider,
            "clear",
            json!({"native9901":{"answer":"delivered9901","events":["user",{"hook":"UserPromptSubmit"},{"stream":"working","modal":true},{"wait":"release","modal":true},{"answer":true,"usage":true},{"hook":"Stop"},"ready"]}}),
        )
        .await;
        let event = t.send("native9901");
        let id = event["d"]["id"].as_str().unwrap().parse::<u64>().unwrap();
        t.blocked().await;
        let hash = discord_token_hash(&format!("fake-{provider}"));
        let path = t.root.path().join(format!(
            "runtime/discord_pending_queue/{provider}/{hash}/{CHANNEL_ID}.json"
        ));
        let snapshot =
            || -> Value { serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap() };
        t.until("native custody before the answer", || {
            snapshot()["retained_inputs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| {
                    entry["input"]["identity"]["primary"] == id
                        && entry["input"]["phase"] == "may_have_sent"
                        && entry["reason"]["kind"] == "unconfirmed"
                        && entry["disposition"] == "native_held"
                })
        })
        .await;
        let script: Value =
            serde_json::from_slice(&std::fs::read(t.evidence.join("script.json")).unwrap())
                .unwrap();
        let endpoint = script["endpoint"].as_str().unwrap();
        let client = Client::builder().no_proxy().build().unwrap();
        let channel = CHANNEL_ID.to_string();
        let session = async || {
            let body: Value = client
                .get(format!("{endpoint}/api/sessions"))
                .header(reqwest::header::ORIGIN, endpoint)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            let rows = body["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row["provider"] == provider && row["channel_id"] == channel)
                .collect::<Vec<_>>();
            assert_eq!(rows.len(), 1, "{body}");
            (
                rows[0]["id"].as_i64().unwrap(),
                rows[0]["status"].clone(),
                rows[0]["tokens"].clone(),
            )
        };
        let (row_id, active, _) = session().await;
        assert_eq!(active, "turn_active");
        t.release();
        t.visible("delivered9901").await;
        t.completed(&event).await;
        t.until("native delivery settled the retained original", || {
            let queue = snapshot();
            queue["retained_inputs"].as_array().unwrap().is_empty()
                && queue["terminal_identities"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|entry| entry["identity"]["primary"] == id)
        })
        .await;
        adk_test_support::test_support::wait::poll_within(
            async || {
                let (id, status, tokens) = session().await;
                assert_eq!(id, row_id);
                (status == "idle" && tokens == 25).then_some(()).ok_or_else(|| {
                    format!("{provider} session {id} status={status} tokens={tokens}, expected idle and 25")
                })
            },
            crate::scenario::FAKE_E2E_WAIT_CAP,
            "hc session after native delivery",
        )
        .await
        .unwrap();
        assert_eq!(t.count("delivered9901"), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_restart_keyed_input_notifies_once_without_replay_pg() {
        await_within(async {
            use crate::discord_mock::CHANNEL_ID;
            use adk_runtime::utils::discord::discord_token_hash;

            let marker = "before-restart8487";
            let answer = "late-receipt8487";
            let mut t = Scenario::start(
                "keyed-restart",
                json!({(marker):{"answer":answer,"events":["dialog",{"wait":"release","modal":true},"user",{"hook":"UserPromptSubmit"},"answer",{"hook":"Stop"},"ready"]}}),
            ).await;
            let event = t.send(marker);
            let id = event["d"]["id"].as_str().unwrap().parse::<u64>().unwrap();
            t.blocked().await;
            let hash = discord_token_hash("fake-claude");
            let path = t.root.path().join(format!("runtime/discord_pending_queue/claude/{hash}/{CHANNEL_ID}.json"));
            let snapshot = || -> Value {
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap()
            };
            let held = || snapshot()["retained_inputs"].as_array().unwrap().iter().any(|entry| {
                entry["input"]["identity"]["primary"] == id && entry["input"]["phase"] == "may_have_sent"
                    && entry["reason"]["kind"] == "unconfirmed" && entry["disposition"] == "native_held"
            });
            t.until("native custody before user receipt", || held()).await;
            let settlement = t.root.path().join(format!("runtime/native-settlement/claude~{hash}/{CHANNEL_ID}.json"));
            let nonce = snapshot()["retained_inputs"][0]["input"]["attempt"]["nonce"].clone();
            let state: Value = serde_json::from_slice(&std::fs::read(settlement).unwrap()).unwrap();
            assert!(state["state"]["attempts"].as_array().unwrap().iter().any(|attempt| {
                attempt[0]["key"] == nonce && attempt[1]["phase"].get("Keyed").is_some()
            }), "{state}");
            let notice = "보낸 글이 전달됐는지 확인하지 못했어요. 원문은 보관했어요";
            assert_eq!(t.count(notice), 0);
            t.assert_inputs(&[marker]);
            assert!(t.reactions(&event).contains("⏳"));

            t.restart().await;
            t.visible(notice).await;
            t.until("hourglass removed with retained notice", || {
                !t.reactions(&event).contains("⏳")
            }).await;
            assert!(held());
            assert_eq!(t.count(notice), 1);
            t.assert_inputs(&[marker]);

            t.release();
            t.visible(answer).await;
            t.completed(&event).await;
            t.until("late receipt removed retained original", || !held()).await;
            t.until("settled original hourglass", || {
                !t.reactions(&event).contains("⏳")
            }).await;
            assert_eq!(t.count(answer), 1);
            assert_eq!(t.count(notice), 1);
            t.assert_inputs(&[marker]);
        }, WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_claude_delivery_retires_held_input_pg() {
        await_within(native_delivery_retires_held_input("claude"), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_codex_delivery_retires_held_input_pg() {
        await_within(native_delivery_retires_held_input("codex"), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_agy_thinking_translates_once_and_keeps_english_when_server_down_pg() {
        await_within(
            async {
                use axum::{Json, Router, routing::post};
                use std::sync::Arc;
                use tokio::{net::TcpListener, sync::{Notify, mpsc}};

                const EN: &str = "I will inspect this fixture and verify the state transition.";
                const KO: &str = "이 시험 자료를 살펴보고 상태가 올바르게 바뀌는지 확인하겠습니다.";
                const STALL_EN: &str = "I will proceed while the translation response is still pending.";
                const DOWN_EN: &str = "I will handle the fixture even when the translator is offline.";
                let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await.unwrap();
                let endpoint = listener.local_addr().unwrap();
                let (requests, mut received) = mpsc::unbounded_channel();
                let reply = Arc::new(Notify::new());
                let route = {
                    let reply = reply.clone();
                    post(move |Json(request): Json<Value>| {
                        let reply = reply.clone();
                        let requests = requests.clone();
                        async move {
                            requests.send(request).unwrap();
                            reply.notified().await;
                            (
                                [(axum::http::header::CONNECTION, "close")],
                                Json(json!({"content": KO, "stopped_limit": false})),
                            )
                        }
                    })
                };
                let server = tokio::spawn(async move {
                    axum::serve(listener, Router::new().route("/completion", route)).await.unwrap();
                });
                let t = Scenario::start_agy_translation(
                    json!({
                        "translate9771":{
                            "events":[{"thought":EN}, {"release_after_thought":"translate-continue"}, "answer"],
                            "answer":"translated-body9771"
                        },
                        "stall9771":{
                            "events":[{"thought":STALL_EN}, {"release_after_thought":"stall-continue"}, "answer"],
                            "answer":"stall-body9771"
                        },
                        "offline9771":{
                            "events":[{"thought":DOWN_EN}, {"release_after_thought":"offline-continue"}, "answer"],
                            "answer":"offline-body9771"
                        }
                    }),
                    endpoint,
                ).await;
                let events = || {
                    std::fs::read_to_string(t.evidence.join("fake-discord-events.jsonl"))
                        .unwrap()
                        .split_inclusive('\n')
                        .filter(|line| line.ends_with('\n'))
                        .map(|line| serde_json::from_str::<Value>(line).unwrap()["event"].clone())
                        .collect::<Vec<_>>()
                };
                let english_id = |events: &[Value], thought: &str| {
                    events.iter().find_map(|event| {
                        event["post"]["content"]
                            .as_str()
                            .is_some_and(|content| content.contains(thought))
                            .then(|| event["id"].as_u64().unwrap())
                    })
                };
                let first = t.send("translate9771");
                t.visible(EN).await;
                let id = english_id(&events(), EN).unwrap();
                assert_eq!(t.count(KO), 0);
                assert_eq!(t.count("translated-body9771"), 0);
                let request = await_within(received.recv(), crate::scenario::FAKE_E2E_WAIT_CAP)
                    .await
                    .unwrap();
                let prompt = request["prompt"].as_str().unwrap();
                assert!(prompt.starts_with("<start_of_turn>user\nYou are a professional English (en) to Korean (ko) translator."));
                assert!(prompt.ends_with(&format!("{EN}<end_of_turn>\n<start_of_turn>model\n")));
                assert!(!prompt.contains("💭 생각"));
                assert_eq!(request["temperature"].as_f64(), Some(0.0));
                assert_eq!(request["n_predict"], 2048);
                assert_eq!(request["stop"], json!(["<end_of_turn>", "<eos>"]));
                assert_eq!(request["cache_prompt"], true);
                reply.notify_one();
                t.visible(KO).await;
                std::fs::write(t.evidence.join("translate-continue"), []).unwrap();
                t.visible("translated-body9771").await;
                t.until("translated agy turn released", || {
                    t.agy_journal(&first).is_some_and(|state| state["ended"] == "Complete")
                }).await;
                assert!(received.try_recv().is_err(), "the same card requested translation twice");
                let stalled_start = events().len();
                let stalled = t.send("stall9771");
                t.visible(STALL_EN).await;
                let stall_id = english_id(&events(), STALL_EN).unwrap();
                let request = await_within(received.recv(), crate::scenario::FAKE_E2E_WAIT_CAP)
                    .await
                    .unwrap();
                assert!(request["prompt"].as_str().unwrap().contains(STALL_EN));
                std::fs::write(t.evidence.join("stall-continue"), []).unwrap();
                await_within(
                    async {
                        t.visible("stall-body9771").await;
                        t.until("agy turn completes without translation response", || {
                            t.agy_journal(&stalled)
                                .is_some_and(|state| state["ended"] == "Complete")
                        }).await;
                    },
                    Duration::from_secs(15),
                ).await;
                server.abort();
                assert!(server.await.unwrap_err().is_cancelled());
                assert_eq!(
                    tokio::net::TcpStream::connect(endpoint).await.unwrap_err().kind(),
                    std::io::ErrorKind::ConnectionRefused
                );

                let offline_start = events().len();
                let second = t.send("offline9771");
                t.visible(DOWN_EN).await;
                t.until("translation endpoint refused before agy turn was sealed", || {
                    t.runtime_log().lines().any(|line| {
                        line.contains("agy thinking translation unavailable")
                            && line.contains("request")
                    })
                }).await;
                std::fs::write(t.evidence.join("offline-continue"), []).unwrap();
                t.visible("offline-body9771").await;
                t.until("offline agy turn released", || {
                    t.agy_journal(&second).is_some_and(|state| state["ended"] == "Complete")
                }).await;
                let delivered = events();
                let offline_id = english_id(&delivered, DOWN_EN).unwrap();
                let channel_posts = |events: &[Value]| {
                    events.iter().filter(|event| {
                        event["channel"] == crate::discord_mock::CHANNEL_ID
                            && !event["post"].is_null()
                    }).count()
                };
                assert_eq!(
                    channel_posts(&delivered[offline_start..]),
                    channel_posts(&delivered[stalled_start..offline_start]),
                    "endpoint refusal should not post a user notice"
                );
                let edits = |mid| {
                    delivered.iter().filter(|event| event["id"] == mid && !event["edit"].is_null())
                        .collect::<Vec<_>>()
                };
                let translated = edits(id);
                assert_eq!(translated.len(), 1, "{translated:?}");
                assert!(translated[0]["edit"]["content"].as_str().unwrap().contains(KO));
                assert!(edits(stall_id).is_empty());
                assert!(edits(offline_id).is_empty());
                assert_eq!(t.count(EN), 0);
                assert_eq!(t.count(KO), 1);
                assert_eq!(t.count(DOWN_EN), 1);
                assert_eq!(t.count("translated-body9771"), 1);
                assert_eq!(t.count("offline-body9771"), 1);
                assert_eq!(t.summaries(), 3);
                t.assert_inputs(&["translate9771", "stall9771", "offline9771"]);
                t.assert_handled();
            },
            WAIT_CAP,
        ).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_agy_quota_notice_and_footer_once_across_restart_pg() {
        await_within(
            async {
                const LIMIT: &str = "계정 사용량 한도에 도달했어요.";
                const RESET: &str = "재설정 시각은 ";
                const ERROR: &str = "-# 답변 실행 실패";
                let mut t = Scenario::start_for(
                    "antigravity",
                    "agy-quota",
                    json!({
                        "quota8651":{"events":["quota"]},
                        "next8651":{"answer":"normal8651"}
                    }),
                )
                .await;
                let assert_notice = |t: &Scenario| {
                    let visible = t
                        .mock
                        .visible_texts(crate::discord_mock::CHANNEL_ID)
                        .join("\n");
                    for text in [LIMIT, RESET, ERROR] {
                        assert_eq!(visible.matches(text).count(), 1, "{visible}");
                    }
                    assert!(
                        !visible.contains("!clear") && !visible.contains("/clear"),
                        "{visible}"
                    );
                    assert!(!visible.contains("다시 시도"), "{visible}");
                    let reset = visible
                        .lines()
                        .find_map(|line| line.strip_prefix(RESET)?.strip_suffix(" KST이에요."))
                        .expect("quota reset time in KST");
                    chrono::NaiveDateTime::parse_from_str(reset, "%Y-%m-%d %H:%M:%S").unwrap()
                };
                let before = chrono::Utc::now();
                let start = std::time::Instant::now();
                let exhausted = t.send("quota8651");
                t.until("agy quota notice and error footer", || {
                    [LIMIT, RESET, ERROR]
                        .into_iter()
                        .all(|text| t.count(text) > 0)
                })
                .await;
                let elapsed = start.elapsed();
                assert!(
                    elapsed <= Duration::from_secs(60),
                    "quota notice took {elapsed:?}"
                );
                let after = chrono::Utc::now();
                let reset = assert_notice(&t);
                eprintln!("agy quota notice and error footer {elapsed:?}, reset {reset} KST");
                let delay = chrono::Duration::seconds(523_000) + chrono::Duration::hours(9);
                assert!((before + delay - chrono::Duration::seconds(1)).naive_utc() <= reset);
                assert!(reset <= (after + delay).naive_utc());
                t.until("quota turn settled", || {
                    t.agy_journal(&exhausted)
                        .is_some_and(|state| state["ended"] == "Complete")
                })
                .await;

                t.restart().await;
                assert_eq!(assert_notice(&t), reset);
                let next = t.send("next8651");
                t.visible("normal8651").await;
                t.until("normal turn settled", || {
                    t.agy_journal(&next)
                        .is_some_and(|state| state["ended"] == "Complete")
                })
                .await;
                assert_eq!(t.count("normal8651"), 1);
                assert_eq!(assert_notice(&t), reset);
                t.assert_inputs(&["quota8651", "next8651"]);
            },
            WAIT_CAP,
        )
        .await;
    }

    async fn completed_agy_turn() -> Scenario {
        let t = Scenario::start_for(
            "antigravity",
            "agy-clear",
            json!({"prompt9824":{"answer":"answer9824"}}),
        )
        .await;
        let input = t.send("prompt9824");
        t.visible("answer9824").await;
        t.until("agy turn released", || {
            t.agy_journal(&input)
                .is_some_and(|state| state["ended"] == "Complete")
        })
        .await;
        t
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_agy_clear_twice_after_completed_turn_pg() {
        await_within(
            async {
                let t = completed_agy_turn().await;
                let replies = [
                    t.slash("clear", "fixture-agy-clear").await,
                    t.slash("clear", "fixture-agy-clear-again").await,
                ];
                assert_eq!(replies, ["대화 세션을 초기화했어요."; 2]);
                t.assert_inputs(&["prompt9824"]);
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_agy_idle_stop_never_claims_a_turn_continues_pg() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        await_within(
            async {
                let t = completed_agy_turn().await;
                let clear = t.slash("clear", "fixture-agy-clear").await;
                assert!(clear.starts_with("대화 세션을 초기화했어요."), "{clear}");
                let idle = t.slash("stop", "fixture-agy-idle-stop").await;
                assert_eq!(idle, "중지할 활성 턴이 없어요.");

                let dir = t.agy_delivery_dir();
                let permissions = fs::metadata(&dir).unwrap().permissions();
                fs::set_permissions(&dir, fs::Permissions::from_mode(0o300)).unwrap();
                let held = t.slash("stop", "fixture-agy-unverified-stop").await;
                fs::set_permissions(dir, permissions).unwrap();
                assert!(held.contains("지금 멈출 턴을 찾지 못했어요."), "{held}");
                assert!(!held.contains("턴은 계속 진행돼요"), "{held}");
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_agy_native_settlement_restart_accepts_announce_once_pg() {
        await_within(Scenario::agy_owner_restart(), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_agy_held_clear_accepts_next_input_once_pg() {
        await_within(Scenario::agy_clear_held_journal(false), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_agy_boot_closes_held_journal_of_cleared_session_pg() {
        await_within(Scenario::agy_clear_held_journal(true), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_agy_restart_mid_turn_joins_new_input_and_stops_pg() {
        await_within(Scenario::agy_restart_mid_turn(), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_agy_active_clear_accepts_next_input_and_reports_idle_stop_pg() {
        await_within(
            async {
                let t = Scenario::start_for(
                    "antigravity",
                    "agy-clear",
                    json!({
                        "first9802":{"events":[{"hold_tool":"stoppable9802"}]},
                        "second9802":{"events":[{"hold_tool":"clearable9802"}]},
                        "after9802":{"answer":"accepted9802"}
                    }),
                )
                .await;
                let first = t.send("first9802");
                t.until("active stoppable tool", || {
                    t.evidence.join("stoppable9802").is_file()
                })
                .await;
                t.send("!stop");
                let requested = "작업을 멈춰 달라고 요청했어요.";
                t.visible(requested).await;
                t.visible("답변을 멈췄어요. 실행 중이던 명령은 남아 있을 수 있어요.")
                    .await;
                t.until("cancelled turn released", || {
                    t.agy_journal(&first)
                        .is_some_and(|state| state["ended"] == "Complete")
                })
                .await;
                assert_eq!(t.count(requested), 1);
                let second = t.send("second9802");
                t.until("active clearable tool", || {
                    t.evidence.join("clearable9802").is_file()
                })
                .await;
                let clear = t.slash("clear", "fixture-agy-clear").await;
                assert!(clear.starts_with("대화 세션을 초기화했어요."), "{clear}");
                t.until("cleared turn has no open custody", || {
                    t.agy_journal(&second).is_some_and(|state| {
                        matches!(state["ended"].as_str(), Some("Cleared" | "Complete"))
                    })
                })
                .await;
                let idle = t.slash("stop", "fixture-agy-idle-stop").await;
                assert!(idle.starts_with("중지할 활성 턴이 없어요."), "{idle}");
                t.send("after9802");
                t.visible("accepted9802").await;
                t.assert_inputs(&["first9802", "second9802", "after9802"]);
                assert_eq!(t.count("accepted9802"), 1);
                assert_eq!(t.count("15분 이상 응답 없음"), 0);
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_hc_parent_confirmed_refusal_notifies_once_without_retry_pg() {
        await_within(Scenario::refused_thread(), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_claude_session_start_timeout_recovers_inputs_pg() {
        use crate::discord_mock::CHANNEL_ID;
        use adk_runtime::utils::discord::discord_token_hash;

        await_within(
            async {
                let t = Scenario::start_with(
                    "claude",
                    "start-timeout",
                    json!({
                        "startup": [{"wait": "release", "modal": true}, "create", {"hook": "SessionStart"}],
                        "steps": {"first9379": {"answer": "first-ok9379"}, "next9379": {"answer": "next-ok9379"}}
                    }),
                    executable(),
                )
                .await;
                let first = t.send("first9379");
                let hash = discord_token_hash("fake-claude");
                let queue = t.root.path().join(format!(
                    "runtime/discord_pending_queue/claude/{hash}/{CHANNEL_ID}.json"
                ));
                t.until("first input retained after SessionStart timed out", || {
                    std::fs::read(&queue)
                        .ok()
                        .and_then(|data| serde_json::from_slice::<Value>(&data).ok())
                        .is_some_and(|s| s["retry"]["wait"]["cause"]["kind"] == "own_launch_timeout")
                })
                .await;
                assert!(t.receipts("inputs").is_empty());
                let released = chrono::Utc::now();
                t.release();
                t.visible("first-ok9379").await;
                t.completed(&first).await;
                t.until("timed-out turn settled", || t.summaries() == 1).await;
                assert_eq!(t.receipts("starts").len(), 1);
                let next = t.send("next9379");
                t.visible("next-ok9379").await;
                t.completed(&next).await;
                t.until("follow-up settled", || t.summaries() == 2).await;
                t.assert_inputs_due(&["first9379", "next9379"], Some(released));
                assert_eq!((t.count("first-ok9379"), t.count("next-ok9379")), (1, 1));
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_long_korean_input_reaches_provider_intact_pg() {
        await_within(
            async {
                let body = format!("long9765{}tail9765", "가".repeat(1500));
                let t = Scenario::start("long", json!({"long9765":{"answer":"long-ok9765"}})).await;
                let event = t.send(&body);
                t.visible("long-ok9765").await;
                t.completed(&event).await;
                let delivered: Vec<usize> = t
                    .receipts("inputs")
                    .iter()
                    .filter_map(|input| input["prompt"].as_str().map(str::len))
                    .collect();
                assert!(
                    t.receipts("inputs").iter().any(|input| input["prompt"]
                        .as_str()
                        .is_some_and(|prompt| prompt.contains(&body))),
                    "{} bytes sent, provider received {delivered:?}",
                    body.len()
                );
                t.assert_inputs(&["long9765", "tail9765"]);
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_replay_duplicate_excerpt_once_pg() {
        await_within(
            async {
                let (t, _) = Scenario::replay_bundle(
                    "claude",
                    "replay",
                    include_str!("../fixtures/e2e_replay/duplicate_excerpt_9379.json"),
                )
                .await;
                t.visible("replayed9379").await;
                t.until("one replay summary", || t.summaries() == 1).await;
                t.assert_inputs(&["excerpt9379"]);
                assert_eq!(t.count("replayed9379"), 1);
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_auto_gate_selects_and_falls_back_on_first_human_message_pg() {
        use crate::discord_mock::{CHANNEL_ID, DecisionFixture};
        use adk_runtime::db::agents::auto_channel_status;

        await_within(
            async {
                let marker = "Compare the synthetic sample.";
                let answer = "synthetic comparison complete";
                let mut baseline = None;
                for (name, enabled, fixture, expected_reason, expected_model, expected_effort) in [
                    (
                        "auto-disabled",
                        false,
                        DecisionFixture::Answer,
                        None,
                        "gpt-5-codex",
                        "medium",
                    ),
                    (
                        "auto-selected",
                        true,
                        DecisionFixture::Answer,
                        Some("selected:중:only"),
                        "gpt-6.3-astra",
                        "high",
                    ),
                    (
                        "auto-error",
                        true,
                        DecisionFixture::Error,
                        Some("selected:중:only"),
                        "gpt-6.3-astra",
                        "high",
                    ),
                    (
                        "auto-timeout",
                        true,
                        DecisionFixture::Timeout,
                        Some("selected:중:only"),
                        "gpt-6.3-astra",
                        "high",
                    ),
                ] {
                    let mut test = Scenario::auto_gate_fixture(
                        name,
                        enabled,
                        json!({(marker):{"answer":answer}}),
                    )
                    .await;
                    test.restart().await;
                    test.auto_gate_capacity().await;
                    let pool = sqlx::PgPool::connect(&test.database.url).await.unwrap();
                    let id = test.slash("model", "auto-picker").await;
                    let card = test
                        .mock
                        .history
                        .lock()
                        .unwrap()
                        .iter()
                        .find(|m| m["id"] == id)
                        .unwrap()
                        .clone();
                    let auto = |card: &Value| {
                        card["components"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .flat_map(|row| row["components"].as_array().unwrap())
                            .find(|part| {
                                part["custom_id"] == format!("agentdesk:model-auto:{CHANNEL_ID}")
                            })
                            .cloned()
                    };
                    assert_eq!(auto(&card).is_some(), enabled, "{name} auto button");
                    if enabled {
                        let button = auto(&card).unwrap();
                        assert_eq!(button["label"], "오토로 바꾸기");
                        if fixture == DecisionFixture::Answer {
                            let saved = test
                                .model_component(
                                    "auto-save",
                                    &card,
                                    json!({"component_type":2,"custom_id":button["custom_id"]}),
                                )
                                .await;
                            assert!(
                                saved["content"]
                                    .as_str()
                                    .unwrap()
                                    .contains("오토를 저장했어요")
                            );
                        } else {
                            test.send("/model auto");
                            test.visible("오토를 저장했어요").await;
                        }
                        assert_eq!(
                            auto_channel_status(&pool, CHANNEL_ID, CHANNEL_ID)
                                .await
                                .unwrap(),
                            (true, None)
                        );
                        if fixture == DecisionFixture::Answer {
                            test.drain().await;
                            test.restart().await;
                            test.auto_gate_capacity().await;
                        }
                        let id = test.slash("model", "auto-reopened-picker").await;
                        let card = test
                            .mock
                            .history
                            .lock()
                            .unwrap()
                            .iter()
                            .find(|m| m["id"] == id)
                            .unwrap()
                            .clone();
                        assert_eq!(auto(&card).unwrap()["disabled"], true);
                        assert!(
                            card["embeds"][0]["description"]
                                .as_str()
                                .unwrap()
                                .starts_with("모델 선택 방식 · 오토\n")
                        );
                    } else {
                        assert_eq!(
                            auto_channel_status(&pool, CHANNEL_ID, CHANNEL_ID)
                                .await
                                .unwrap(),
                            (false, None)
                        );
                    }
                    *test.mock.decision_fixture.lock().unwrap() = Some(fixture);
                    let sent = Instant::now();
                    let event = test.send(marker);
                    test.visible(answer).await;
                    let first_reply = sent.elapsed();
                    test.upgrade_completed(&event).await;
                    test.assert_inputs(&[marker]);
                    assert_eq!(test.count(answer), 1);
                    let inputs = test.receipts("inputs");
                    let starts = test.receipts("starts");
                    assert_eq!(inputs.len(), 1, "{name}");
                    assert_eq!(starts.len(), 1, "{name}");
                    assert_eq!(inputs[0]["pid"], starts[0]["pid"], "{name}");
                    assert_eq!(starts[0]["model"], expected_model, "{name}");
                    assert_eq!(starts[0]["effort"], expected_effort, "{name}");

                    let (mode, assignment) = auto_channel_status(&pool, CHANNEL_ID, CHANNEL_ID)
                        .await
                        .unwrap();
                    assert_eq!(mode, enabled);
                    if let Some(reason) = expected_reason {
                        let assignment = assignment.expect("auto assignment persisted");
                        assert_eq!(assignment.provider.as_str(), "codex");
                        assert_eq!(assignment.model, expected_model);
                        assert_eq!(assignment.effort, expected_effort);
                        assert_eq!(assignment.reason, reason, "{name}");
                    } else {
                        assert!(assignment.is_none());
                    }
                    assert_eq!(
                        test.mock.decision_calls.load(Ordering::SeqCst),
                        usize::from(enabled),
                        "{name}"
                    );
                    eprintln!(
                        "fake auto case={name} first_reply_ms={} decision_calls={} first_answers=1",
                        first_reply.as_millis(),
                        test.mock.decision_calls.load(Ordering::SeqCst)
                    );
                    if !enabled {
                        baseline = Some(first_reply);
                    } else if fixture != DecisionFixture::Answer {
                        let overhead = first_reply.saturating_sub(baseline.unwrap());
                        eprintln!(
                            "fake auto case={name} extra_delay_ms={}",
                            overhead.as_millis()
                        );
                        assert!(
                            overhead <= Duration::from_secs(5),
                            "{name} extra delay {overhead:?}"
                        );
                    }
                    pool.close().await;
                    test.assert_handled();
                }
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_auto_gate_rejects_missing_isolation_and_external_gateway_pg() {
        await_within(
            async {
                let test = Scenario::auto_gate_fixture("auto-isolation", true, json!({})).await;
                test.rejected_auto_gate(
                    |cmd| {
                        cmd.env_remove("AGENTDESK_ROOT_DIR");
                    },
                    "fake decision fixture isolation rejected",
                )
                .await;
                test.rejected_auto_gate(
                    |cmd| {
                        cmd.env_remove("AGENTDESK_DISCORD_API_BASE_URL");
                    },
                    "fake decision fixture isolation rejected",
                )
                .await;
                test.rejected_auto_gate(
                    |cmd| {
                        cmd.env("AGENTDESK_DISCORD_API_BASE_URL", "http://192.0.2.1:1234");
                    },
                    "AGENTDESK_DISCORD_API_BASE_URL rejected",
                )
                .await;
                test.rejected_auto_gate(
                    |cmd| {
                        cmd.arg("synthetic-forbidden-bot-token");
                    },
                    "fake decision fixture isolation rejected",
                )
                .await;
                test.rejected_auto_gate(
                    |cmd| {
                        cmd.env("GEMINI_API_KEY", "synthetic-forbidden-gate-key");
                    },
                    "fake decision fixture isolation rejected",
                )
                .await;
                let path = test.root.path().join("agentdesk.yaml");
                let original = std::fs::read(&path).unwrap();
                let mut config: Value = serde_yaml::from_slice(&original).unwrap();
                config["projects"]["pick_order_command"] = json!(["/usr/bin/false"]);
                std::fs::write(&path, serde_yaml::to_string(&config).unwrap()).unwrap();
                test.rejected_auto_gate(|_| {}, "fake decision fixture isolation rejected")
                    .await;
                std::fs::write(&path, original).unwrap();
                *test.mock.gateway_reply.lock().unwrap() =
                    Some(json!({"url":"ws://192.0.2.1:1234/gateway"}));
                test.rejected_auto_gate(|_| {}, "loopback host without credentials required")
                    .await;
                assert_eq!(test.mock.decision_calls.load(Ordering::SeqCst), 0);
                assert_eq!(test.mock.ready.load(Ordering::SeqCst), 0);
                assert!(test.receipts("starts").is_empty());
                test.assert_handled();
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_auto_gate_withholds_private_non_owner_and_secret_first_text_pg() {
        use crate::discord_mock::{CHANNEL_ID, NON_OWNER_USER_ID};

        await_within(
            async {
                let allowed_owner_ch = CHANNEL_ID;
                let blocked_ch = CHANNEL_ID + 10;
                let allowed_other_ch = CHANNEL_ID + 11;
                let allowed_secret_ch = CHANNEL_ID + 12;

                let control_text = "오늘 일정 정리해 줘";
                let blocked_text = "가족 모임 사진 정리해 줘";
                let non_owner_text = "생활 가계부 정리해 줘";
                let secret_text = "서버 비번은 synthetic9876 야";

                let steps = json!({
                    (control_text): {"answer": "control-ok"},
                    (blocked_text): {"answer": "blocked-ok"},
                    (non_owner_text): {"answer": "non-owner-ok"},
                    (secret_text): {"answer": "secret-ok"},
                });
                let mut test = Scenario::auto_gate_fixture_with(
                    "auto-privacy-c8",
                    true,
                    steps,
                    |config| {
                        let template = config["agents"][0].clone();
                        let make_agent = |id: &str, name: &str, channel: u64| {
                            let mut agent = template.clone();
                            agent["id"] = json!(id);
                            agent["name"] = json!(name);
                            agent["channels"]["codex"]["id"] = json!(channel.to_string());
                            agent["channels"]["codex"]["name"] = json!(id);
                            agent
                        };
                        config["agents"] = json!([
                            make_agent(
                                "family-allowed-owner",
                                "Family Allowed Owner",
                                allowed_owner_ch
                            ),
                            make_agent("family-blocked", "Family Blocked", blocked_ch),
                            make_agent(
                                "life-allowed-other",
                                "Life Allowed Other",
                                allowed_other_ch
                            ),
                            make_agent(
                                "family-allowed-secret",
                                "Family Allowed Secret",
                                allowed_secret_ch
                            ),
                        ]);
                        config["discord"]["auto_reads_owner_text"] = json!([
                            "family-allowed-owner",
                            "life-allowed-other",
                            "family-allowed-secret",
                        ]);
                        config["discord"]["bots"]["provider_2"]["auth"] = json!({
                            "allowed_user_ids": [NON_OWNER_USER_ID],
                        });
                    },
                    |mock| {
                        mock.allow_guild_channel(allowed_owner_ch, "family-allowed-owner");
                        mock.allow_guild_channel(blocked_ch, "family-blocked");
                        mock.allow_guild_channel(allowed_other_ch, "life-allowed-other");
                        mock.allow_guild_channel(allowed_secret_ch, "family-allowed-secret");
                        mock.allow_user(NON_OWNER_USER_ID);
                    },
                )
                .await;

                test.restart().await;
                test.auto_gate_capacity().await;
                for ch in [blocked_ch, allowed_other_ch, allowed_secret_ch] {
                    test.wait_channel_ready(ch).await;
                }
                for ch in [
                    allowed_owner_ch,
                    blocked_ch,
                    allowed_other_ch,
                    allowed_secret_ch,
                ] {
                    test.send_to(ch, "/model auto");
                    test.visible_in(ch, "오토를 저장했어요").await;
                }

                let control_event = test.send_to(allowed_owner_ch, control_text);
                test.visible_in(allowed_owner_ch, "control-ok").await;
                test.upgrade_completed(&control_event).await;
                assert_eq!(test.mock.decision_calls.load(Ordering::SeqCst), 1);
                assert_eq!(
                    test.mock.decision_first_text_calls.load(Ordering::SeqCst),
                    1
                );

                let blocked_event = test.send_to(blocked_ch, blocked_text);
                test.visible_in(blocked_ch, "blocked-ok").await;
                test.upgrade_completed(&blocked_event).await;
                assert_eq!(test.mock.decision_calls.load(Ordering::SeqCst), 2);
                assert_eq!(
                    test.mock.decision_first_text_calls.load(Ordering::SeqCst),
                    1
                );

                let non_owner_event = test.send_to_as(
                    allowed_other_ch,
                    NON_OWNER_USER_ID,
                    "other-user",
                    non_owner_text,
                );
                test.visible_in(allowed_other_ch, "non-owner-ok").await;
                test.upgrade_completed(&non_owner_event).await;
                assert_eq!(test.mock.decision_calls.load(Ordering::SeqCst), 3);
                assert_eq!(
                    test.mock.decision_first_text_calls.load(Ordering::SeqCst),
                    1
                );

                let secret_event = test.send_to(allowed_secret_ch, secret_text);
                test.visible_in(allowed_secret_ch, "secret-ok").await;
                test.upgrade_completed(&secret_event).await;
                assert_eq!(test.mock.decision_calls.load(Ordering::SeqCst), 4);
                assert_eq!(
                    test.mock.decision_first_text_calls.load(Ordering::SeqCst),
                    1
                );

                let inputs = test.mock.decision_inputs.lock().unwrap().clone();
                assert_eq!(inputs.len(), 4);
                let control_payload: Value = serde_json::from_str(&inputs[0]).unwrap();
                assert_eq!(control_payload["채널"], "개인·생활");
                assert_eq!(control_payload["첫 글"], control_text);
                for (idx, withheld) in
                    [(1, blocked_text), (2, non_owner_text), (3, "synthetic9876")]
                {
                    let payload: Value = serde_json::from_str(&inputs[idx]).unwrap();
                    assert_eq!(payload["채널"], "개인·생활");
                    assert!(payload.get("첫 글").is_none(), "{payload}");
                    assert!(!inputs[idx].contains(withheld), "{}", inputs[idx]);
                }

                let events_log =
                    std::fs::read_to_string(test.evidence.join("fake-discord-events.jsonl"))
                        .unwrap();
                let decision_events: Vec<Value> = events_log
                    .lines()
                    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                    .filter_map(|row| row.get("event")?.get("decision_fixture").cloned())
                    .collect();
                assert_eq!(
                    decision_events,
                    vec![
                        json!({"calls": 1, "with_first_text": 1, "has_first_text": true}),
                        json!({"calls": 2, "with_first_text": 1, "has_first_text": false}),
                        json!({"calls": 3, "with_first_text": 1, "has_first_text": false}),
                        json!({"calls": 4, "with_first_text": 1, "has_first_text": false}),
                    ]
                );
                test.assert_handled();
            },
            WAIT_CAP,
        )
        .await;
    }

    async fn slash_for(
        test: &Scenario,
        bot_id: u64,
        channel_id: u64,
        channel_name: &str,
        command: &str,
        token: &'static str,
    ) -> String {
        use crate::discord_mock::{
            GUILD_ID, SlashExchange, USER_ID, discord_user_json, guild_channel_json,
        };

        let interaction = test.mock.message_id();
        assert!(
            test.mock
                .slash
                .lock()
                .unwrap()
                .insert(
                    token,
                    SlashExchange {
                        bot: bot_id,
                        interaction,
                        channel: channel_id,
                        deferred: false,
                        reply: None,
                        original: None,
                    },
                )
                .is_none()
        );
        let command_id = match command {
            "stop" => 98021,
            "clear" => 98022,
            "model" => 8688,
            _ => panic!("unexpected slash command: {command}"),
        };
        test.mock
            .dispatch
            .send(json!({
                "op": 0,
                "t": "INTERACTION_CREATE",
                "d": {
                    "id": interaction.to_string(),
                    "application_id": bot_id.to_string(),
                    "guild_id": GUILD_ID.to_string(),
                    "type": 2,
                    "channel_id": channel_id.to_string(),
                    "channel": guild_channel_json(channel_id, channel_name),
                    "data": {"id": command_id.to_string(), "name": command, "type": 1, "options": []},
                    "member": {
                        "user": discord_user_json(USER_ID, "queue-user", false),
                        "roles": [],
                        "deaf": false,
                        "mute": false,
                        "flags": 0
                    },
                    "token": token,
                    "version": 1,
                    "locale": "ko",
                    "guild_locale": "ko",
                    "entitlements": [],
                    "attachment_size_limit": 10485760
                }
            }))
            .unwrap();
        let reply = || test.mock.slash.lock().unwrap()[token].reply.clone();
        test.until("slash reply", || reply().is_some()).await;
        reply().unwrap()
    }

    async fn component_for(
        test: &Scenario,
        bot_id: u64,
        channel_id: u64,
        token: &'static str,
        card: &Value,
        data: Value,
    ) -> Value {
        use crate::discord_mock::{GUILD_ID, SlashExchange, USER_ID, discord_user_json};

        let interaction = test.mock.message_id();
        assert!(
            test.mock
                .slash
                .lock()
                .unwrap()
                .insert(
                    token,
                    SlashExchange {
                        bot: bot_id,
                        interaction,
                        channel: channel_id,
                        deferred: false,
                        reply: None,
                        original: Some(card.clone()),
                    },
                )
                .is_none()
        );
        test.mock
            .dispatch
            .send(json!({
                "op": 0,
                "t": "INTERACTION_CREATE",
                "d": {
                    "id": interaction.to_string(),
                    "application_id": bot_id.to_string(),
                    "guild_id": GUILD_ID.to_string(),
                    "type": 3,
                    "channel_id": channel_id.to_string(),
                    "data": data,
                    "user": discord_user_json(USER_ID, "queue-user", false),
                    "token": token,
                    "version": 1,
                    "locale": "ko",
                    "entitlements": [],
                    "attachment_size_limit": 10485760,
                    "message": card
                }
            }))
            .unwrap();
        test.until("component reply", || {
            test.mock.slash.lock().unwrap()[token].reply.is_some()
        })
        .await;
        test.mock.slash.lock().unwrap()[token]
            .original
            .clone()
            .unwrap()
    }

    fn model_picker_menu(card: &Value) -> (String, Vec<String>) {
        let menu = card["components"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|row| row["components"].as_array().unwrap())
            .find(|part| {
                part["type"] == 3
                    && part["custom_id"]
                        .as_str()
                        .is_some_and(|id| id.starts_with("agentdesk:model-picker:"))
            })
            .unwrap();
        let custom_id = menu["custom_id"].as_str().unwrap().to_owned();
        let options = menu["options"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|opt| opt["value"].as_str().map(str::to_owned))
            .collect();
        (custom_id, options)
    }

    fn read_dcserver_logs(test: &Scenario) -> String {
        let mut combined = String::new();
        for path in [
            test.root.path().join("logs/dcserver.stdout.log"),
            test.evidence.join("dcserver.stdout.log"),
            test.evidence.join("dcserver.stderr.log"),
        ] {
            if let Ok(content) = std::fs::read_to_string(path) {
                combined.push_str(&content);
                combined.push('\n');
            }
        }
        combined
    }

    fn starts_for(test: &Scenario, provider: &str) -> Vec<Value> {
        let suffix = format!("/bin/{provider}");
        test.receipts("starts")
            .into_iter()
            .filter(|row| {
                row["script"]
                    .as_str()
                    .is_some_and(|script| script.ends_with(&suffix))
            })
            .collect()
    }

    fn write_codex_models_cache(root: &std::path::Path, catalog: &Value) {
        let serialized = catalog.to_string();
        for home in [root.join("home/.codex"), root.join("codex-home")] {
            std::fs::create_dir_all(&home).unwrap();
            std::fs::write(home.join("models_cache.json"), &serialized).unwrap();
        }
    }

    async fn wait_provider_channel_ready(
        test: &Scenario,
        origin: &str,
        provider: &str,
        channel: u64,
    ) {
        use adk_test_support::test_support::wait::poll_within;

        let client = Client::builder().no_proxy().build().unwrap();
        let channel = channel.to_string();
        poll_within(
            async || {
                test.assert_handled();
                let health = client
                    .get(format!("{origin}/api/health/detail"))
                    .header(reqwest::header::ORIGIN, origin)
                    .send()
                    .await
                    .map_err(|e| e.to_string())?
                    .json::<Value>()
                    .await
                    .map_err(|e| e.to_string())?;
                let connected = health["providers"].as_array().is_some_and(|rows| {
                    rows.iter()
                        .any(|row| row["name"] == provider && row["connected"] == true)
                });
                let ready = health["tui_o_writer_readiness"]
                    .as_array()
                    .is_some_and(|rows| {
                        rows.iter().any(|row| {
                            row["channel_id"] == channel
                                && row["provider"] == provider
                                && row["accepts"] == true
                        })
                    });
                if connected && ready {
                    Ok(())
                } else {
                    Err(format!(
                        "waiting for {provider} channel {channel}: {health}"
                    ))
                }
            },
            crate::scenario::FAKE_E2E_WAIT_CAP,
            "provider channel readiness",
        )
        .await
        .unwrap();
    }

    async fn ingest_provider_capacity(origin: &str, provider: &str) {
        let now = chrono::Utc::now().timestamp_millis();
        let reply = Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("{origin}/api/rate-limits/ingest"))
            .json(&json!({
                "provider": provider,
                "profile_id": "default",
                "available": true,
                "observed_at_millis": now,
                "captured_at_millis": now,
                "windows": [
                    {"key": "session", "remaining_pct": 90.0, "resets_at_millis": now + 3_600_000},
                    {"key": "weekly", "remaining_pct": 90.0, "resets_at_millis": now + 3_600_000}
                ]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::NO_CONTENT);
    }

    async fn pick_manual_model(
        test: &Scenario,
        bot_id: u64,
        channel_id: u64,
        channel_name: &str,
        tokens: [&'static str; 3],
        target_model: &str,
    ) -> Value {
        let card_id = slash_for(test, bot_id, channel_id, channel_name, "model", tokens[0]).await;
        let card = test
            .mock
            .history
            .lock()
            .unwrap()
            .iter()
            .find(|m| m["id"] == card_id)
            .unwrap()
            .clone();
        let (custom_id, options) = model_picker_menu(&card);
        assert!(
            options.iter().any(|opt| opt == target_model),
            "expected {target_model} in {options:?}"
        );
        let selected = component_for(
            test,
            bot_id,
            channel_id,
            tokens[1],
            &card,
            json!({"component_type": 3, "custom_id": custom_id, "values": [target_model]}),
        )
        .await;
        let save = selected["components"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|row| row["components"].as_array().unwrap())
            .find(|button| button["label"] == "저장")
            .unwrap();
        assert_eq!(save["disabled"], false);
        component_for(
            test,
            bot_id,
            channel_id,
            tokens[2],
            &selected,
            json!({"component_type": 2, "custom_id": save["custom_id"]}),
        )
        .await
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_auto_policy_hot_reload_and_manual_override_pg() {
        use crate::discord_mock::{BOT_ID, CHANNEL_ID, DecisionFixture};
        use adk_runtime::db::agents::auto_channel_status;
        use std::os::unix::fs::PermissionsExt;

        await_within(
            async {
                const CODEX_CH: u64 = CHANNEL_ID;
                const CLAUDE_CH: u64 = CHANNEL_ID + 10;
                const THREAD_ID: u64 = CHANNEL_ID + 20;
                const CLAUDE_BOT: u64 = BOT_ID;
                const CODEX_BOT: u64 = BOT_ID + 1;

                let steps = json!({
                    "codex-low-prompt": {"answer": "codex-low-reply"},
                    "codex-mid-prompt": {"answer": "codex-mid-reply"},
                    "codex-high-prompt": {"answer": "codex-high-reply"},
                    "codex-max-prompt": {"answer": "codex-max-reply"},
                    "claude-low-prompt": {"answer": "claude-low-reply"},
                    "claude-mid-prompt": {"answer": "claude-mid-reply"},
                    "claude-high-prompt": {"answer": "claude-high-reply"},
                    "claude-max-prompt": {"answer": "claude-max-reply"},
                    "claude-manual-prompt": {"answer": "claude-manual-reply"},
                    "codex-open-followup": {"answer": "codex-open-followup-reply"},
                    "codex-thread-hot": {"answer": "codex-thread-hot-reply"},
                    "codex-clear-hot": {"answer": "codex-clear-hot-reply"},
                    "codex-after-invalid": {"answer": "codex-after-invalid-reply"},
                    "codex-no-candidates": {"answer": "codex-no-candidates-reply"},
                    "codex-manual-sol": {"answer": "codex-manual-sol-reply"},
                });
                let mut test = Scenario::auto_gate_fixture_with(
                    "auto-policy-e2e",
                    true,
                    steps,
                    |config| {
                        let work = config["agents"][0]["channels"]["codex"]["workspace"].clone();
                        let prompt =
                            config["agents"][0]["channels"]["codex"]["prompt_file"].clone();
                        config["config_hot_reload"] = json!(true);
                        config["providers"] = json!({
                            "codex": {"runtime": "tui"},
                            "claude": {"runtime": "tui"}
                        });
                        config["agents"].as_array_mut().unwrap().push(json!({
                            "id": "claude-scenario",
                            "name": "Claude Scenario",
                            "provider": "claude",
                            "channels": {
                                "claude": {
                                    "id": CLAUDE_CH.to_string(),
                                    "name": "claude-scenario",
                                    "workspace": work,
                                    "prompt_file": prompt,
                                    "runtime": "tui",
                                    "model": "haiku",
                                    "reasoning_effort": "low"
                                }
                            }
                        }));
                    },
                    |mock| {
                        mock.allow_guild_channel(CLAUDE_CH, "claude-scenario");
                    },
                )
                .await;

                let root = test.root.path().to_path_buf();
                let claude_script = include_str!("../fixtures/hc_t14_fake_provider.py")
                    .replace("__ROOT__", &json!(&root).to_string())
                    .replace("__CASE__", &json!(&test.evidence).to_string())
                    .replace("__PROVIDER__", &json!("claude").to_string());
                let start_needle = "    append(CASE / \"provider-starts.jsonl\", launch)";
                assert!(claude_script.contains(start_needle));
                let claude_script = claude_script.replacen(
                    start_needle,
                    "    if PROVIDER == \"claude\":\n        launch[\"model\"] = args[args.index(\"--model\") + 1] if \"--model\" in args else None\n        launch[\"effort\"] = args[args.index(\"--effort\") + 1] if \"--effort\" in args else None\n    append(CASE / \"provider-starts.jsonl\", launch)",
                    1,
                );
                let claude_bin = root.join("bin/claude");
                std::fs::write(&claude_bin, claude_script).unwrap();
                std::fs::set_permissions(&claude_bin, std::fs::Permissions::from_mode(0o700))
                    .unwrap();

                let full_codex_catalog = json!({
                    "models": [
                        {"slug": "gpt-5-codex", "display_name": "Usual Codex", "visibility": "list",
                            "supported_reasoning_levels": [{"effort": "medium"}]},
                        {"slug": "gpt-6-sol", "display_name": "Codex Sol", "visibility": "list",
                            "supported_reasoning_levels": [{"effort": "low"}, {"effort": "medium"}, {"effort": "high"}]},
                        {"slug": "gpt-6-luna", "display_name": "Codex Luna", "visibility": "list",
                            "supported_reasoning_levels": [{"effort": "low"}, {"effort": "medium"}, {"effort": "high"}]},
                        {"slug": "gpt-6.3-astra", "display_name": "Codex Astra", "visibility": "list",
                            "supported_reasoning_levels": [{"effort": "low"}, {"effort": "medium"}, {"effort": "high"}, {"effort": "xhigh"}]},
                        {"slug": "gpt-7-newmodel", "display_name": "Codex Unlisted", "visibility": "list",
                            "supported_reasoning_levels": [{"effort": "low"}, {"effort": "medium"}, {"effort": "high"}, {"effort": "xhigh"}]}
                    ]
                });
                write_codex_models_cache(&root, &full_codex_catalog);

                for cred_dir in [root.join("home/.claude"), root.join("claude-config")] {
                    std::fs::create_dir_all(&cred_dir).unwrap();
                    let cred_file = cred_dir.join(".credentials.json");
                    std::fs::write(
                        &cred_file,
                        json!({"claudeAiOauth": {"accessToken": "fake-claude-login"}}).to_string(),
                    )
                    .unwrap();
                    std::fs::set_permissions(&cred_file, std::fs::Permissions::from_mode(0o600))
                        .unwrap();
                }
                let claude_cache_dir = root.join("home/.claude/cache");
                std::fs::create_dir_all(&claude_cache_dir).unwrap();
                std::fs::write(
                    claude_cache_dir.join("gateway-models.json"),
                    json!({
                        "fetchedAt": chrono::Utc::now().timestamp_millis(),
                        "models": [{"id": "claude-new-9", "displayName": "Claude New 9"}]
                    })
                    .to_string(),
                )
                .unwrap();

                let yaml_path = root.join("agentdesk.yaml");
                let initial_config: Value =
                    serde_yaml::from_slice(&std::fs::read(&yaml_path).unwrap()).unwrap();
                assert!(initial_config["discord"].get("auto_models").is_none());
                let port = initial_config["server"]["port"].as_u64().unwrap();
                let origin = format!("http://127.0.0.1:{port}");

                test.restart().await;
                wait_provider_channel_ready(&test, &origin, "claude", CLAUDE_CH).await;
                test.until("hot-reload watcher enabled", || {
                    read_dcserver_logs(&test).contains("config file hot-reload watching enabled")
                })
                .await;
                test.auto_gate_capacity().await;
                ingest_provider_capacity(&origin, "claude").await;

                let pool = sqlx::PgPool::connect(&test.database.url).await.unwrap();

                let codex_picker_id = slash_for(
                    &test,
                    CODEX_BOT,
                    CODEX_CH,
                    "scenario",
                    "model",
                    "codex-picker-init",
                )
                .await;
                let codex_card = test
                    .mock
                    .history
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|m| m["id"] == codex_picker_id)
                    .unwrap()
                    .clone();
                let (_, codex_options) = model_picker_menu(&codex_card);
                for slug in ["gpt-6-sol", "gpt-6-luna", "gpt-6.3-astra", "gpt-7-newmodel"] {
                    assert!(
                        codex_options.iter().any(|v| v == slug),
                        "missing {slug} in {codex_options:?}"
                    );
                }

                let claude_picker_id = slash_for(
                    &test,
                    CLAUDE_BOT,
                    CLAUDE_CH,
                    "claude-scenario",
                    "model",
                    "claude-picker-init",
                )
                .await;
                let claude_card = test
                    .mock
                    .history
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|m| m["id"] == claude_picker_id)
                    .unwrap()
                    .clone();
                let (_, claude_options) = model_picker_menu(&claude_card);
                for slug in ["sonnet", "opus", "fable", "claude-new-9"] {
                    assert!(
                        claude_options.iter().any(|v| v == slug),
                        "missing {slug} in {claude_options:?}"
                    );
                }

                test.send_to(CODEX_CH, "/model auto");
                test.visible_in(CODEX_CH, "오토를 저장했어요").await;
                test.send_to(CLAUDE_CH, "/model auto");
                test.visible_in(CLAUDE_CH, "오토를 저장했어요").await;

                for (idx, (difficulty, prompt, reply, expected_effort, clear_token)) in [
                    (
                        "하",
                        "codex-low-prompt",
                        "codex-low-reply",
                        "low",
                        Some("codex-clear-low"),
                    ),
                    (
                        "중",
                        "codex-mid-prompt",
                        "codex-mid-reply",
                        "medium",
                        Some("codex-clear-mid"),
                    ),
                    (
                        "상",
                        "codex-high-prompt",
                        "codex-high-reply",
                        "high",
                        Some("codex-clear-high"),
                    ),
                    ("극상", "codex-max-prompt", "codex-max-reply", "xhigh", None),
                ]
                .into_iter()
                .enumerate()
                {
                    *test.mock.decision_fixture.lock().unwrap() =
                        Some(DecisionFixture::Choice(difficulty));
                    let event = test.send_to(CODEX_CH, prompt);
                    test.visible_in(CODEX_CH, reply).await;
                    test.upgrade_completed(&event).await;
                    let starts = starts_for(&test, "codex");
                    assert_eq!(starts.len(), idx + 1, "codex {difficulty}");
                    assert_eq!(starts[idx]["model"], "gpt-6.3-astra", "codex {difficulty}");
                    assert_eq!(starts[idx]["effort"], expected_effort, "codex {difficulty}");
                    let (mode, assigned) = auto_channel_status(&pool, CODEX_CH, CODEX_CH)
                        .await
                        .unwrap();
                    assert!(mode);
                    let assigned = assigned.unwrap();
                    assert_eq!(assigned.provider.as_str(), "codex");
                    assert_eq!(assigned.model, "gpt-6.3-astra");
                    assert_eq!(assigned.effort, expected_effort);
                    assert_eq!(assigned.reason, format!("selected:{difficulty}:only"));
                    if let Some(token) = clear_token {
                        let cleared =
                            slash_for(&test, CODEX_BOT, CODEX_CH, "scenario", "clear", token).await;
                        assert!(cleared.starts_with("대화 세션을 초기화했어요."), "{cleared}");
                    }
                }
                let codex_default_starts = starts_for(&test, "codex");
                assert!(codex_default_starts.iter().all(|row| {
                    row["model"] != "gpt-6-sol"
                        && row["model"] != "gpt-6-luna"
                        && row["model"] != "gpt-7-newmodel"
                }));

                for (
                    idx,
                    (difficulty, prompt, reply, expected_model, expected_effort, clear_token),
                ) in [
                    (
                        "하",
                        "claude-low-prompt",
                        "claude-low-reply",
                        "sonnet",
                        "low",
                        "claude-clear-low",
                    ),
                    (
                        "중",
                        "claude-mid-prompt",
                        "claude-mid-reply",
                        "sonnet",
                        "medium",
                        "claude-clear-mid",
                    ),
                    (
                        "상",
                        "claude-high-prompt",
                        "claude-high-reply",
                        "opus",
                        "high",
                        "claude-clear-high",
                    ),
                    (
                        "극상",
                        "claude-max-prompt",
                        "claude-max-reply",
                        "opus",
                        "max",
                        "claude-clear-max",
                    ),
                ]
                .into_iter()
                .enumerate()
                {
                    *test.mock.decision_fixture.lock().unwrap() =
                        Some(DecisionFixture::Choice(difficulty));
                    let event = test.send_to(CLAUDE_CH, prompt);
                    test.visible_in(CLAUDE_CH, reply).await;
                    test.upgrade_completed(&event).await;
                    let starts = starts_for(&test, "claude");
                    assert_eq!(starts.len(), idx + 1, "claude {difficulty}");
                    assert_eq!(starts[idx]["model"], expected_model, "claude {difficulty}");
                    assert_eq!(starts[idx]["effort"], expected_effort, "claude {difficulty}");
                    let (mode, assigned) = auto_channel_status(&pool, CLAUDE_CH, CLAUDE_CH)
                        .await
                        .unwrap();
                    assert!(mode);
                    let assigned = assigned.unwrap();
                    assert_eq!(assigned.provider.as_str(), "claude");
                    assert_eq!(assigned.model, expected_model);
                    assert_eq!(assigned.effort, expected_effort);
                    assert_eq!(assigned.reason, format!("selected:{difficulty}:only"));
                    let cleared = slash_for(
                        &test,
                        CLAUDE_BOT,
                        CLAUDE_CH,
                        "claude-scenario",
                        "clear",
                        clear_token,
                    )
                    .await;
                    assert!(cleared.starts_with("대화 세션을 초기화했어요."), "{cleared}");
                }
                let claude_auto_starts = starts_for(&test, "claude");
                assert!(
                    claude_auto_starts
                        .iter()
                        .all(|row| row["model"] != "fable" && row["model"] != "claude-new-9")
                );

                let mut hot_config = initial_config.clone();
                hot_config["discord"]["auto_models"] = json!({
                    "providers": {
                        "codex": {
                            "middle": ["luna"],
                            "highest": ["luna"]
                        }
                    },
                    "difficulties": {
                        "중": {
                            "tier": "middle",
                            "effort": "low"
                        }
                    }
                });
                let replace_yaml = |body: &str| {
                    let tmp_path = yaml_path.with_extension("yaml.tmp");
                    std::fs::write(&tmp_path, body).unwrap();
                    std::fs::rename(&tmp_path, &yaml_path).unwrap();
                };
                let applied_count = || {
                    read_dcserver_logs(&test)
                        .matches("config hot-reload applied")
                        .count()
                };
                let hot_yaml = serde_yaml::to_string(&hot_config).unwrap();
                let applied_before = applied_count();
                replace_yaml(&hot_yaml);
                test.until("config hot-reload applied", || applied_count() > applied_before)
                    .await;

                let open_starts_before = starts_for(&test, "codex").len();
                let open_followup = test.send_to(CODEX_CH, "codex-open-followup");
                test.visible_in(CODEX_CH, "codex-open-followup-reply").await;
                test.upgrade_completed(&open_followup).await;
                assert_eq!(starts_for(&test, "codex").len(), open_starts_before);
                let (_, open_assigned) = auto_channel_status(&pool, CODEX_CH, CODEX_CH)
                    .await
                    .unwrap();
                assert_eq!(open_assigned.unwrap().model, "gpt-6.3-astra");

                *test.mock.decision_fixture.lock().unwrap() = Some(DecisionFixture::Choice("중"));
                let thread_event = test.send_to(THREAD_ID, "codex-thread-hot");
                test.visible_in(THREAD_ID, "codex-thread-hot-reply").await;
                test.upgrade_completed(&thread_event).await;
                let codex_starts = starts_for(&test, "codex");
                assert_eq!(codex_starts.len(), open_starts_before + 1);
                assert_eq!(codex_starts.last().unwrap()["model"], "gpt-6-luna");
                assert_eq!(codex_starts.last().unwrap()["effort"], "low");
                let (thread_mode, thread_assigned) =
                    auto_channel_status(&pool, THREAD_ID, CODEX_CH)
                        .await
                        .unwrap();
                assert!(thread_mode);
                let thread_assigned = thread_assigned.unwrap();
                assert_eq!(thread_assigned.model, "gpt-6-luna");
                assert_eq!(thread_assigned.effort, "low");
                assert_eq!(thread_assigned.reason, "selected:중:only");

                let cleared = slash_for(
                    &test,
                    CODEX_BOT,
                    CODEX_CH,
                    "scenario",
                    "clear",
                    "codex-clear-hot",
                )
                .await;
                assert!(cleared.starts_with("대화 세션을 초기화했어요."), "{cleared}");
                let hot_event = test.send_to(CODEX_CH, "codex-clear-hot");
                test.visible_in(CODEX_CH, "codex-clear-hot-reply").await;
                test.upgrade_completed(&hot_event).await;
                let codex_starts = starts_for(&test, "codex");
                assert_eq!(codex_starts.len(), open_starts_before + 2);
                assert_eq!(codex_starts.last().unwrap()["model"], "gpt-6-luna");
                assert_eq!(codex_starts.last().unwrap()["effort"], "low");

                let mut invalid_config = hot_config.clone();
                invalid_config["discord"]["auto_models"]["difficulties"]["중"]["effort"] =
                    json!("turbo");
                let invalid_yaml = serde_yaml::to_string(&invalid_config).unwrap();
                let rejected_before = read_dcserver_logs(&test)
                    .matches("config hot-reload rejected invalid config; keeping running config")
                    .count();
                let write_invalid = |attempt: usize| {
                    let body = if attempt == 0 {
                        invalid_yaml.clone()
                    } else {
                        format!("# reload-retry-{attempt}\n{invalid_yaml}")
                    };
                    replace_yaml(&body);
                };
                let mut attempt = 0usize;
                write_invalid(attempt);
                let mut last_write = Instant::now();
                test.until("invalid hot-reload rejected", || {
                    let logs = read_dcserver_logs(&test);
                    if logs
                        .matches(
                            "config hot-reload rejected invalid config; keeping running config",
                        )
                        .count()
                        > rejected_before
                        && logs.contains("invalid effort 'turbo'")
                    {
                        return true;
                    }
                    if last_write.elapsed() >= Duration::from_secs(3) {
                        attempt += 1;
                        write_invalid(attempt);
                        last_write = Instant::now();
                    }
                    false
                })
                .await;

                let cleared = slash_for(
                    &test,
                    CODEX_BOT,
                    CODEX_CH,
                    "scenario",
                    "clear",
                    "codex-clear-invalid",
                )
                .await;
                assert!(cleared.starts_with("대화 세션을 초기화했어요."), "{cleared}");
                let after_invalid = test.send_to(CODEX_CH, "codex-after-invalid");
                test.visible_in(CODEX_CH, "codex-after-invalid-reply").await;
                test.upgrade_completed(&after_invalid).await;
                let codex_starts = starts_for(&test, "codex");
                assert_eq!(codex_starts.len(), open_starts_before + 3);
                assert_eq!(codex_starts.last().unwrap()["model"], "gpt-6-luna");
                assert_eq!(codex_starts.last().unwrap()["effort"], "low");

                let applied_before = applied_count();
                replace_yaml(&hot_yaml);
                test.until("valid config restored", || applied_count() > applied_before)
                    .await;

                let no_candidate_catalog = json!({
                    "models": [
                        {"slug": "gpt-5-codex", "display_name": "Usual Codex", "visibility": "list",
                            "supported_reasoning_levels": [{"effort": "medium"}]},
                        {"slug": "gpt-7-newmodel", "display_name": "Codex Unlisted", "visibility": "list",
                            "supported_reasoning_levels": [{"effort": "high"}]}
                    ]
                });
                write_codex_models_cache(&root, &no_candidate_catalog);
                let cleared = slash_for(
                    &test,
                    CODEX_BOT,
                    CODEX_CH,
                    "scenario",
                    "clear",
                    "codex-clear-nocand",
                )
                .await;
                assert!(cleared.starts_with("대화 세션을 초기화했어요."), "{cleared}");
                let nocand_event = test.send_to(CODEX_CH, "codex-no-candidates");
                test.visible_in(CODEX_CH, "codex-no-candidates-reply").await;
                test.upgrade_completed(&nocand_event).await;
                let codex_starts = starts_for(&test, "codex");
                assert_eq!(codex_starts.len(), open_starts_before + 4);
                assert_eq!(codex_starts.last().unwrap()["model"], "gpt-5-codex");
                assert_eq!(codex_starts.last().unwrap()["effort"], "medium");
                let (nocand_mode, nocand_assigned) =
                    auto_channel_status(&pool, CODEX_CH, CODEX_CH)
                        .await
                        .unwrap();
                assert!(nocand_mode);
                let nocand_assigned = nocand_assigned.unwrap();
                assert_eq!(nocand_assigned.model, "gpt-5-codex");
                assert_eq!(nocand_assigned.effort, "medium");
                assert_eq!(nocand_assigned.reason, "no_candidates");

                let saved_claude = pick_manual_model(
                    &test,
                    CLAUDE_BOT,
                    CLAUDE_CH,
                    "claude-scenario",
                    [
                        "claude-picker-manual",
                        "claude-select-fable",
                        "claude-save-fable",
                    ],
                    "fable",
                )
                .await;
                let claude_notice = saved_claude["content"].as_str().unwrap();
                assert!(
                    claude_notice.contains("오토를 껐어요.") && claude_notice.contains("fable"),
                    "{claude_notice}"
                );
                assert_eq!(
                    auto_channel_status(&pool, CLAUDE_CH, CLAUDE_CH)
                        .await
                        .unwrap(),
                    (false, None)
                );
                let calls_before_claude_manual = test.mock.decision_calls.load(Ordering::SeqCst);
                let manual_claude = test.send_to(CLAUDE_CH, "claude-manual-prompt");
                test.visible_in(CLAUDE_CH, "claude-manual-reply").await;
                test.upgrade_completed(&manual_claude).await;
                let claude_starts = starts_for(&test, "claude");
                assert_eq!(claude_starts.len(), 5);
                assert_eq!(claude_starts[4]["model"], "fable");
                assert_eq!(
                    test.mock.decision_calls.load(Ordering::SeqCst),
                    calls_before_claude_manual
                );

                write_codex_models_cache(&root, &full_codex_catalog);
                let cleared = slash_for(
                    &test,
                    CODEX_BOT,
                    CODEX_CH,
                    "scenario",
                    "clear",
                    "codex-clear-manual",
                )
                .await;
                assert!(cleared.starts_with("대화 세션을 초기화했어요."), "{cleared}");
                let saved_codex = pick_manual_model(
                    &test,
                    CODEX_BOT,
                    CODEX_CH,
                    "scenario",
                    ["codex-picker-manual", "codex-select-sol", "codex-save-sol"],
                    "gpt-6-sol",
                )
                .await;
                let codex_notice = saved_codex["content"].as_str().unwrap();
                assert!(
                    codex_notice.contains("오토를 껐어요.")
                        && codex_notice.contains("gpt-6-sol"),
                    "{codex_notice}"
                );
                assert_eq!(
                    auto_channel_status(&pool, CODEX_CH, CODEX_CH)
                        .await
                        .unwrap(),
                    (false, None)
                );
                let calls_before_codex_manual = test.mock.decision_calls.load(Ordering::SeqCst);
                let manual_codex = test.send_to(CODEX_CH, "codex-manual-sol");
                test.visible_in(CODEX_CH, "codex-manual-sol-reply").await;
                test.upgrade_completed(&manual_codex).await;
                let codex_starts = starts_for(&test, "codex");
                assert_eq!(codex_starts.len(), open_starts_before + 5);
                assert_eq!(codex_starts.last().unwrap()["model"], "gpt-6-sol");
                assert_eq!(
                    test.mock.decision_calls.load(Ordering::SeqCst),
                    calls_before_codex_manual
                );

                pool.close().await;
                test.assert_handled();
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_hc_model_save_does_not_refuse_three_followups_pg() {
        await_within(
            async {
                let markers = ["warm8688", "one8688", "two8688", "three8688"];
                let steps: serde_json::Map<String, Value> = markers
                    .iter()
                    .map(|m| (m.to_string(), json!({"answer":format!("received-{m}")})))
                    .collect();
                let t = Scenario::start("model8688", Value::Object(steps)).await;
                let id = t.slash("model", "picker8688").await;
                let warm = t.send(markers[0]);
                t.visible("received-warm8688").await;
                t.upgrade_completed(&warm).await;
                let card = t
                    .mock
                    .history
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|m| m["id"] == id)
                    .unwrap()
                    .clone();
                let rows = card["components"].as_array().unwrap();
                assert_eq!(rows.len(), 4);
                for provider in ["claude", "codex", "antigravity"] {
                    let id = format!("agentdesk:model-picker:{}:{provider}", crate::discord_mock::CHANNEL_ID);
                    let row = rows.iter().find(|row| row["components"][0]["custom_id"] == id).unwrap();
                    let menus = row["components"].as_array().unwrap();
                    assert_eq!(menus.len(), 1);
                    let options = menus[0]["options"].as_array().unwrap();
                    assert!(!options.is_empty());
                    assert!(options.iter().all(|o| o["value"].as_str().is_some_and(|v| !v.is_empty() && !v.contains('|'))));
                }
                let menu = &rows[0]["components"][0];
                assert!(
                    menu["options"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|o| o["value"] == "sonnet")
                );
                let selected = t
                    .model_component(
                        "select8688",
                        &card,
                        json!({
                            "component_type":3,"custom_id":menu["custom_id"],"values":["sonnet"]
                        }),
                    )
                    .await;
                let save = selected["components"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .flat_map(|row| row["components"].as_array().unwrap())
                    .find(|button| button["label"] == "저장")
                    .unwrap();
                assert_eq!(save["disabled"], false);
                let saved = t
                    .model_component(
                        "save8688",
                        &selected,
                        json!({
                            "component_type":2,"custom_id":save["custom_id"]
                        }),
                    )
                    .await;
                let notice = saved["content"].as_str().unwrap();
                assert!(
                    notice.contains("모델을 `sonnet`로 저장했어요. 다음 글부터 적용돼요. 지금 대화는 그대로 이어져요."),
                    "{notice}"
                );
                for marker in &markers[1..] {
                    let input = t.send(marker);
                    t.visible(&format!("received-{marker}")).await;
                    t.upgrade_completed(&input).await;
                }
                t.assert_inputs(&markers);
                assert_eq!(t.count("model session reset pending"), 0);
                assert_eq!(t.count("적용하지 않았"), 0);
                assert_eq!(t.count(notice), 1);
            },
            WAIT_CAP,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_ownerless_tui_turn_completes_the_joined_message_pg() {
        await_within(async {
            let t = Scenario::start("tui9985", json!({"warm9985":{
                "answer":"ready9985","events":["user",{"hook":"UserPromptSubmit"},"answer",{"hook":"Stop"},"ready",{"background":{"prompt":"tui-direct9985"}}]
            }})).await;
            let warm = t.send("warm9985");
            t.upgrade_completed(&warm).await;
            std::fs::write(t.evidence.join("background"), "").unwrap();
            let opened = t.evidence.join("streaming.json");
            t.until("TUI opened its own turn", || opened.is_file()).await;
            let turn: Value = serde_json::from_slice(&std::fs::read(opened).unwrap()).unwrap();
            let joined = t.send("join9985");
            t.until("Discord input reached the direct TUI turn",||t.receipts("inputs").iter().any(|r|
                r["turn"]==turn["turn"] && r["current"].as_str().unwrap().contains("join9985"))).await;
            t.until("join acknowledged", ||t.reactions(&joined).contains("➕")).await;
            std::fs::write(t.evidence.join("finish-background"), "").unwrap();
            t.until("joined input finished", || t.reactions(&joined).into_iter().collect::<Vec<_>>()==["✅"]).await;
            t.assert_inputs(&["warm9985","join9985"]);
        },WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_background_parent_accepts_next_input_without_backstop_pg() {
        await_within(async {
            let t = Scenario::start("parent8691", json!({
                "first8691": {"answer":"parent-done8691","events":[
                    "user", {"hook":"UserPromptSubmit"},
                    {"record":{"type":"assistant","uuid":"86910000-0000-4000-8000-000000000001","apiBlockIndex":0,"message":{"role":"assistant","id":"msg-task8691","stop_reason":"tool_use","content":[
                        {"type":"tool_use","id":"child8691","name":"Task","input":{"run_in_background":true,"description":"stand by"}}]}}},
                    {"record":{"type":"user","uuid":"86910000-0000-4000-8000-000000000002","toolUseResult":{"isAsync":true,"status":"async_launched","agentId":"a8691"},"message":{"role":"user","content":[
                        {"type":"tool_result","tool_use_id":"child8691","content":"background task started"}]}}},
                    "answer",{"mark":"parent-ended8691"},"ready"]},
                "next8691":{"answer":"next-done8691"}
            })).await;
            let first = t.send("first8691");
            let mark = t.evidence.join("parent-ended8691");
            t.until("background task parent ended without a Stop hook", || mark.exists()).await;
            let next = t.send("next8691");
            let mark: Value = serde_json::from_slice(&std::fs::read(mark).unwrap()).unwrap();
            let ended: chrono::DateTime<chrono::Utc> = serde_json::from_value(mark["at"].clone()).unwrap();
            t.assert_background_followup(&next, "next8691", ended).await;
            t.visible("parent-done8691").await;
            t.visible("next-done8691").await;
            t.upgrade_completed(&first).await;
            t.upgrade_completed(&next).await;
            t.assert_inputs(&["first8691", "next8691"]);
            let acks: Vec<_> = t.reaction_changes(&first).into_iter().filter(|(_, emoji)| emoji == "✅").map(|(added,_)| added).collect();
            assert_eq!(acks, [true]);
            assert_eq!(t.count("첫 전달 시도 중"), 0);
            assert!(!t.runtime_log().contains("no terminal was ever submitted"));
        }, WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_replay_incident_20261220_native_receipt_settles_pg() {
        let first = replay_native_receipt("incident9969", 0).await;
        assert_eq!(first, replay_native_receipt("repeat9969", 0).await);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_replay_delayed_session_start_pg() {
        replay_native_receipt("delayed9969", 1000).await;
    }

    async fn replay_native_receipt(name: &str, delay_ms: u64) -> Value {
        await_within(
            async {
                let bundle = include_str!(
                    "../fixtures/e2e_replay/incident_20261220_2343_native_receipt.json"
                );
                let mut playback: Value = serde_json::from_str(bundle).unwrap();
                playback["startup"][0]["delay_ms"] = json!(delay_ms);
                let (t, inputs) =
                    Scenario::replay_bundle("claude", name, &playback.to_string()).await;
                t.until("first replay input", || !t.receipts("inputs").is_empty())
                    .await;
                assert_eq!(
                    t.receipts("inputs")[0]["transcript_exists"],
                    false,
                    "the cold launch exposed its transcript before receiving the first input"
                );
                t.visible("out1-9969").await;
                t.completed(&inputs[0]).await;
                t.visible("out2-9969").await;
                t.completed(&inputs[1]).await;
                t.assert_injection_delay(&inputs[1], "in2-9969");
                t.assert_inputs(&["in1-9969", "in2-9969"]);
                let receipts = t.receipts("inputs");
                for key in ["session_id", "source"] {
                    let first = receipts[0][key].as_str().unwrap();
                    assert!(!first.is_empty());
                    assert_eq!(receipts[1][key], first);
                }
                assert_eq!(receipts[1]["transcript_exists"], true);
                assert_eq!(t.count("out1-9969"), 1);
                assert_eq!(t.count("out2-9969"), 1);
                for event in &inputs {
                    t.upgrade_completed(event).await;
                }
                t.until("both replay footers", || t.summaries() == 2).await;
                let delivered: Vec<_> = t
                    .receipts("inputs")
                    .iter()
                    .map(|input| {
                        let body = input["current"].as_str().unwrap();
                        ["in1-9969", "in2-9969"]
                            .into_iter()
                            .filter(|marker| body.contains(*marker))
                            .collect::<Vec<_>>()
                    })
                    .collect();
                let wire =
                    std::fs::read_to_string(t.evidence.join("fake-discord-events.jsonl")).unwrap();
                json!([delivered, replay_writes(&wire, &inputs)])
            },
            WAIT_CAP,
        )
        .await
    }

    fn replay_writes(wire: &str, inputs: &[Value]) -> (Vec<Value>, Vec<Value>) {
        let mut ids: Vec<u64> = inputs
            .iter()
            .map(|input| input["d"]["id"].as_str().unwrap().parse().unwrap())
            .collect();
        let mut stable = |id: u64| {
            if let Some(i) = ids.iter().position(|known| *known == id) {
                i
            } else {
                ids.push(id);
                ids.len() - 1
            }
        };
        let mut messages = Vec::new();
        let mut reactions = std::collections::BTreeSet::new();
        for line in wire
            .split_inclusive('\n')
            .filter(|line| line.ends_with('\n'))
        {
            let row: Value = serde_json::from_str(line).unwrap();
            let event = &row["event"];
            if let Some(op) = ["post", "edit"]
                .into_iter()
                .find(|key| event.get(key).is_some())
            {
                let payload = &event[op];
                let text: Vec<_> = payload["content"]
                    .as_str()
                    .unwrap_or_default()
                    .lines()
                    .map(|line| {
                        if line.starts_with("-# ⏱") {
                            "-# ⏱"
                        } else if line.starts_with("-# ✅") {
                            "-# ✅"
                        } else {
                            line
                        }
                    })
                    .collect();
                let id = stable(event["id"].as_u64().unwrap());
                let reply = payload
                    .pointer("/message_reference/message_id")
                    .and_then(Value::as_str)
                    .map(|s| stable(s.parse().unwrap()));
                messages.push(json!([op, id, reply, text]));
            } else if let (Some(method @ ("PUT" | "DELETE")), Some((_, tail))) = (
                event["method"].as_str(),
                event["uri"]
                    .as_str()
                    .and_then(|s| s.split_once("/messages/")),
            ) && let Some((message, reaction)) = tail.split_once("/reactions/")
            {
                let shown = (stable(message.parse().unwrap()), reaction.to_owned());
                if method == "PUT" {
                    reactions.insert(shown);
                } else {
                    reactions.remove(&shown);
                }
            }
        }
        assert!(messages.iter().any(|w| w[0] == "post"));
        assert!(!reactions.is_empty());
        (
            messages,
            reactions.into_iter().map(|shown| json!(shown)).collect(),
        )
    }

    #[tokio::test]
    async fn fake_discord_unknown_request_fails_with_evidence_pg() {
        if std::env::var_os("FAKE_E2E_UNKNOWN_REQUEST").is_some() {
            let test = Scenario::start("unknown", json!({})).await;
            test.unregistered().await;
            return;
        }
        let scratch = tempfile::tempdir().unwrap();
        let evidence = std::env::var_os("FAKE_E2E_EVIDENCE")
            .map(|root| tempfile::tempdir_in(root).unwrap().keep())
            .unwrap_or_else(|| scratch.path().to_owned());
        let output = await_within(
            tokio::process::Command::new(std::env::current_exe().unwrap())
                .arg("fake_discord_unknown_request_fails_with_evidence_pg")
                .args(["--test-threads=1", "--nocapture"])
                .env("FAKE_E2E_UNKNOWN_REQUEST", "1")
                .env("FAKE_E2E_EVIDENCE", &evidence)
                .kill_on_drop(true)
                .output(),
            WAIT_CAP,
        )
        .await
        .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success()
                && stderr.contains("unhandled Discord requests")
                && stderr.contains("GET /api/v10/unregistered"),
            "{stderr}"
        );
        let dir = std::fs::read_dir(&evidence)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        for name in [
            "fake-discord-events.jsonl",
            "provider-starts.jsonl",
            "provider-inputs.jsonl",
            "dcserver.stdout.log",
            "dcserver.stderr.log",
            "hc-terminals.json",
        ] {
            assert!(dir.join(name).is_file(), "{name}");
        }
        assert!(
            std::fs::read_to_string(dir.join("fake-discord-events.jsonl"))
                .unwrap()
                .contains("/api/v10/unregistered")
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_default_node_new_thread_pg() {
        await_within(Scenario::default_node_new_thread(), WAIT_CAP).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_agy_origins_reach_channel_owner_once_pg() {
        await_within(Scenario::agy_origins_with_channel_owner(), WAIT_CAP).await;
    }
}
