//! E2E Smoke Test — shared server + API lifecycle verification
//!
//! Splits the original full-lifecycle smoke test into focused scenarios while
//! reusing a single agentdesk process per test binary for faster, clearer
//! failures.

use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{
    Mutex, Once, OnceLock,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

/// A shared AgentDesk server process reused across smoke tests.
struct TestServer {
    child: Mutex<Child>,
    port: u16,
    temp_dir: PathBuf,
    database: SmokeDatabase,
}

/// The server refuses to boot without PostgreSQL, so the shared server gets a
/// database of its own on the same fixture server the lib PG tests use.
struct SmokeDatabase {
    admin_url: String,
    name: String,
    url: String,
}

impl SmokeDatabase {
    fn create() -> Self {
        let base = std::env::var("POSTGRES_TEST_DATABASE_URL_BASE")
            .ok()
            .map(|value| value.trim().trim_end_matches('/').to_string())
            .filter(|value| !value.is_empty())
            .expect("PG required but POSTGRES_TEST_DATABASE_URL_BASE unset");
        let base = explicit_fixture_base(&base)
            .unwrap_or_else(|error| panic!("POSTGRES_TEST_DATABASE_URL_BASE: {error}"));
        let admin_db =
            std::env::var("POSTGRES_TEST_ADMIN_DB").unwrap_or_else(|_| "postgres".to_string());
        let name = format!("agentdesk_e2e_smoke_{}", uuid::Uuid::new_v4().simple());
        let database = Self {
            admin_url: fixture_database_url(&base, &admin_db),
            url: fixture_database_url(&base, &name),
            name,
        };
        database
            .admin(format!("CREATE DATABASE \"{}\"", database.name))
            .expect("failed to create smoke-test database");
        database
    }

    fn drop_database(&self) {
        let _ = self.admin(format!(
            "DROP DATABASE IF EXISTS \"{}\" WITH (FORCE)",
            self.name
        ));
    }

    /// Runs one statement on its own thread and runtime, because callers sit
    /// inside a test's runtime or an atexit hook where blocking is not allowed.
    fn admin(&self, sql: String) -> Result<(), sqlx::Error> {
        let admin_url = self.admin_url.clone();
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("failed to build admin runtime")
                .block_on(async move {
                    use sqlx::Connection;
                    let mut connection = sqlx::PgConnection::connect(&admin_url).await?;
                    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                        .execute(&mut connection)
                        .await?;
                    connection.close().await
                })
        })
        .join()
        .expect("admin statement thread panicked")
    }
}

/// The base must name its server like the lib fixtures' (`fixture_target.rs`): sqlx
/// fills a missing host or port from PGHOST/PGPORT, which could be any server.
fn explicit_fixture_base(base: &str) -> Result<url::Url, String> {
    let url = url::Url::parse(base).map_err(|error| format!("not a URL: {error}"))?;
    let host = url.host_str().filter(|host| !host.is_empty());
    let Some(host) = host else {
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

/// `base` pointed at `database`: replaces the path and drops `dbname`, which sqlx reads last.
fn fixture_database_url(base: &url::Url, database: &str) -> String {
    let mut url = base.clone();
    url.set_path(&format!("/{database}"));
    let query: Vec<(String, String)> = base
        .query_pairs()
        .filter(|(key, _)| key != "dbname")
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    url.set_query(None);
    if !query.is_empty() {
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
    /// Start an isolated AgentDesk server on a random available port.
    fn start(database: SmokeDatabase) -> Self {
        let port = get_free_port();
        let temp_dir = create_server_temp_dir();
        let data_dir = temp_dir.join("data");
        std::fs::create_dir_all(&data_dir).expect("failed to create data dir");

        // Write a minimal config file.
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
  db_name: "test.sqlite"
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

    /// Poll health endpoint until the server is ready (max 30 seconds).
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
static SHARED_SERVER_CLEANUP: Once = Once::new();
static SHARED_SERVER_STARTS: AtomicUsize = AtomicUsize::new(0);
static RESOURCE_COUNTER: AtomicUsize = AtomicUsize::new(0);
static TEST_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

extern "C" fn cleanup_shared_server() {
    if let Some(server) = SHARED_SERVER.get() {
        if let Ok(mut child) = server.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
        server.database.drop_database();
        let _ = std::fs::remove_dir_all(&server.temp_dir);
    }
}

fn shared_server() -> &'static TestServer {
    SHARED_SERVER.get_or_init(|| {
        let database = SmokeDatabase::create();
        SHARED_SERVER_CLEANUP.call_once(|| unsafe {
            let _ = libc::atexit(cleanup_shared_server);
        });
        SHARED_SERVER_STARTS.fetch_add(1, Ordering::SeqCst);
        TestServer::start(database)
    })
}

async fn suite_lock() -> tokio::sync::MutexGuard<'static, ()> {
    TEST_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

fn create_server_temp_dir() -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "agentdesk-e2e-{}-{}",
        std::process::id(),
        RESOURCE_COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    if path.exists() {
        let _ = std::fs::remove_dir_all(&path);
    }
    std::fs::create_dir_all(&path).expect("failed to create server temp dir");
    path
}

fn next_resource_name(prefix: &str) -> String {
    format!(
        "{prefix}-{}",
        RESOURCE_COUNTER.fetch_add(1, Ordering::SeqCst)
    )
}

fn next_channel_id() -> String {
    format!(
        "12345678{:010}",
        RESOURCE_COUNTER.fetch_add(1, Ordering::SeqCst)
    )
}

fn get_free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("failed to bind for port");
    listener.local_addr().unwrap().port()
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
        let guard = suite_lock().await;
        let server = shared_server();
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

// ── Smoke Tests ────────────────────────────────────────────────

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
    use crate::discord_mock::{self, CHANNEL_ID, DiscordMockState, GUILD_ID, USER_ID};
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within, poll_within};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixStream;

    struct Process(Child);
    impl Drop for Process {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    struct Scenario {
        root: tempfile::TempDir,
        evidence: PathBuf,
        database: SmokeDatabase,
        mock: DiscordMockState,
        origin: String,
        server: Option<Process>,
        herdr: Option<Process>,
        transport: tokio::task::JoinHandle<()>,
    }

    impl Drop for Scenario {
        fn drop(&mut self) {
            self.server.take();
            self.herdr.take();
            self.transport.abort();
            self.database.drop_database();
            if std::thread::panicking() {
                eprintln!("evidence {}", self.evidence.display());
                for file in [
                    "dcserver.stderr.log",
                    "dcserver.stdout.log",
                    "fake-discord-events.jsonl",
                    "provider-error.json",
                ] {
                    let log = fs::read_to_string(self.evidence.join(file)).unwrap_or_default();
                    eprintln!(
                        "{file} {}",
                        log.lines()
                            .rev()
                            .take(15)
                            .collect::<Vec<_>>()
                            .into_iter()
                            .rev()
                            .collect::<Vec<_>>()
                            .join("\n")
                    );
                }
            }
        }
    }

    impl Scenario {
        async fn new(name: &str) -> Self {
            assert!(fs::read_dir("/sys/class/net").is_ok());
            let interfaces = fs::read_to_string("/proc/net/dev").unwrap();
            assert_eq!(
                interfaces
                    .lines()
                    .skip(2)
                    .map(|line| line.split(':').next().unwrap().trim())
                    .collect::<Vec<_>>(),
                ["lo"],
                "requires loopback-only namespace"
            );
            let root = tempfile::Builder::new()
                .prefix("adk-")
                .tempdir_in("/tmp")
                .unwrap();
            let evidence = std::env::var_os("FAKE_E2E_EVIDENCE")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir)
                .join(format!("{name}-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&evidence).unwrap();
            let evidence = evidence.canonicalize().unwrap();
            let r = root.path();
            for dir in [
                "bin",
                "home/.config/herdr",
                "tmp",
                "run",
                "work",
                "data",
                "claude-config",
            ] {
                fs::create_dir_all(r.join(dir)).unwrap();
            }
            fs::set_permissions(r.join("run"), fs::Permissions::from_mode(0o700)).unwrap();
            let config = r.join("home/.config/herdr/config.toml");
            fs::write(&config, "[session]\nresume_agents_on_restore = false\n").unwrap();
            let herdr =
                PathBuf::from(std::env::var_os("ADK_TEST_HERDR_BIN").expect("real Herdr required"))
                    .canonicalize()
                    .unwrap();
            std::os::unix::fs::symlink(herdr, r.join("bin/herdr")).unwrap();
            let provider = r.join("bin/claude");
            let script = include_str!("../fixtures/herdr_t14_fake_provider.py")
                .replace("__ROOT__", &json!(r).to_string())
                .replace("__CASE__", &json!(evidence).to_string())
                .replace("__PROVIDER__", "'claude'");
            fs::write(&provider, script).unwrap();
            fs::set_permissions(&provider, fs::Permissions::from_mode(0o700)).unwrap();
            fs::write(r.join("prompt.md"), "Answer the current message.").unwrap();
            let config = json!({
                "server":{"port":get_free_port(),"host":"127.0.0.1"},
                "cluster":{"instance_id":"local-test"},
                "discord":{"guild_id":GUILD_ID.to_string(),"owner_id":USER_ID,"bots":{
                    "provider":{"provider":"claude","token":"fake-claude"},
                    "provider_2":{"provider":"codex","token":"fake-codex"},
                    "announce":{"token":"fake-announce"},"notify":{"token":"fake-notify"}}},
                "providers":{"claude":{"runtime":"tui"}},
                "agents":[{"id":"scenario","name":"Scenario","provider":"claude","channels":{
                    "claude":{"id":CHANNEL_ID.to_string(),"name":"scenario","workspace":r.join("work"),"prompt_file":r.join("prompt.md"),"runtime":"tui"}
                }}],
                "runtime":{"herdr_turn_enabled":true,"followup_prompt_ready_timeout_secs":2},
                "session_hosts":{"herdr":{"default_endpoint":"local","endpoints":{"local":{
                    "mode":"user_default","execution_node":"local-test","socket_path":r.join("home/.config/herdr/herdr.sock"),"herdr_session":"default"
                }}}},
                "github":{"repos":[],"sync_interval_minutes":0},
                "data":{"dir":r.join("data"),"db_name":"test.sqlite"},"database":{"enabled":true}
            });
            fs::write(
                r.join("agentdesk.yaml"),
                serde_yaml::to_string(&config).unwrap(),
            )
            .unwrap();
            let mock = DiscordMockState::new();
            mock.park_first_placeholder.store(false, Ordering::SeqCst);
            mock.allow_guild_channel(CHANNEL_ID, "scenario");
            mock.allow_guild_channel(CHANNEL_ID + 10, "other");
            *mock.events.lock().unwrap() =
                Some(fs::File::create(evidence.join("fake-discord-events.jsonl")).unwrap());
            let (origin, _, transport) = discord_mock::start(mock.clone()).await;
            let mut test = Self {
                root,
                evidence,
                database: SmokeDatabase::create(),
                mock,
                origin,
                server: None,
                herdr: None,
                transport,
            };
            let mut cmd = test.command(test.root.path().join("bin/herdr"), "herdr");
            test.herdr = Some(Process(cmd.arg("server").spawn().unwrap()));
            test.until("Herdr socket", || {
                UnixStream::connect(test.root.path().join("home/.config/herdr/herdr.sock")).is_ok()
            })
            .await;
            test.restart().await;
            test
        }

        fn command(&self, bin: PathBuf, name: &str) -> Command {
            let r = self.root.path();
            let log = |stream: &str| {
                fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(self.evidence.join(format!("{name}.{stream}.log")))
                    .unwrap()
            };
            let mut cmd = Command::new(bin);
            cmd.env_clear()
                .current_dir(r.join("work"))
                .env("PATH", format!("{}:/usr/bin:/bin", r.join("bin").display()))
                .env("HOME", r.join("home"))
                .env("XDG_CONFIG_HOME", r.join("home/.config"))
                .env("XDG_RUNTIME_DIR", r.join("run"))
                .env("TMPDIR", r.join("tmp"))
                .env("HERDR_SOCKET_PATH", r.join("home/.config/herdr/herdr.sock"))
                .env(
                    "HERDR_CONFIG_PATH",
                    r.join("home/.config/herdr/config.toml"),
                )
                .env("CLAUDE_CONFIG_DIR", r.join("claude-config"))
                .env("SHELL", "/bin/bash")
                .env("TERM", "xterm-256color")
                .env("LANG", "C.UTF-8")
                .stdin(Stdio::null())
                .stdout(log("stdout"))
                .stderr(log("stderr"));
            cmd
        }

        async fn restart(&mut self) {
            self.server.take();
            let before = self.mock.ready.load(Ordering::SeqCst);
            let r = self.root.path();
            let mut cmd = self.command(
                std::env::var_os("FAKE_E2E_AGENTDESK")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| env!("CARGO_BIN_EXE_agentdesk").into()),
                "dcserver",
            );
            cmd.arg("dcserver")
                .env("AGENTDESK_ROOT_DIR", r)
                .env("AGENTDESK_CONFIG", r.join("agentdesk.yaml"))
                .env("DATABASE_URL", &self.database.url)
                .env("RUST_LOG", "info")
                .env(
                    "AGENTDESK_DISCORD_API_BASE_URL",
                    format!("{}/api/v10", self.origin),
                );
            let mut server = Process(cmd.spawn().unwrap());
            self.until("loopback READY", || {
                if let Some(status) = server.0.try_wait().unwrap() {
                    panic!("dcserver exited before loopback READY ({status})");
                }
                self.mock.ready.load(Ordering::SeqCst) > before
            })
            .await;
            self.server = Some(server);
        }

        async fn until(&self, what: &str, mut condition: impl FnMut() -> bool) {
            poll_within(
                async || {
                    self.assert_handled();
                    condition()
                        .then_some(())
                        .ok_or_else(|| format!("pending {what}"))
                },
                Duration::from_secs(12),
                what,
            )
            .await
            .unwrap();
        }

        fn assert_handled(&self) {
            let unknown = self.mock.unhandled.lock().unwrap().clone();
            assert!(unknown.is_empty(), "unhandled Discord requests {unknown:?}");
        }

        fn send(&self, marker: &str) {
            let now = chrono::Utc::now();
            let id = ((now.timestamp_millis() as u64 - 1420070400000) << 22)
                + self.mock.history.lock().unwrap().len() as u64;
            let mut message = discord_mock::history_message_json(id, marker, false);
            message["timestamp"] = json!(now);
            message["guild_id"] = json!(GUILD_ID.to_string());
            self.mock.seed_history_message(message.clone());
            self.mock
                .dispatch
                .send(json!({"op":0,"t":"MESSAGE_CREATE","d":message}))
                .unwrap();
        }

        fn receipts(&self, kind: &str) -> Vec<Value> {
            fs::read_to_string(self.evidence.join(format!("provider-{kind}.jsonl")))
                .unwrap_or_default()
                .split_inclusive('\n')
                .filter(|line| line.ends_with('\n'))
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        }

        fn summaries(&self) -> usize {
            self.mock
                .delivered_texts()
                .iter()
                .flat_map(|text| text.lines())
                .filter(|line| line.starts_with("-# ⏱") || line.starts_with("-# ✅"))
                .count()
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_discord_herdr_restart_mid_turn_delivers_once_and_drains_queued_inputs_pg() {
        await_within(
            async {
                let test = &mut Scenario::new("restart").await;
                let markers = ["first9379", "second9379", "third9379"];
                fs::write(
                    test.evidence.join("script.json"),
                    json!({
                        "first9379":{"stream":"working9379","answer":"result-one9379"},
                        "second9379":{"answer":"result-two9379"},
                        "third9379":{"answer":"result-three9379"}
                    })
                    .to_string(),
                )
                .unwrap();
                test.send(markers[0]);
                test.until("streaming", || {
                    test.evidence.join("streaming.json").is_file()
                })
                .await;
                for marker in &markers[1..] {
                    let prior = test.mock.channel_posts.lock().unwrap().len();
                    test.send(marker);
                    test.until("queued input notice", || {
                        test.mock
                            .channel_posts
                            .lock()
                            .unwrap()
                            .iter()
                            .skip(prior)
                            .any(|(_, text)| text.contains("큐"))
                    })
                    .await;
                }
                test.restart().await;
                fs::write(test.evidence.join("release"), "").unwrap();
                test.until("FIFO completion", || {
                    test.summaries() >= 3
                        && test
                            .mock
                            .delivered_texts()
                            .iter()
                            .any(|s| s.contains("result-three9379"))
                })
                .await;
                let starts = test.receipts("starts");
                assert!(!starts.is_empty());
                for start in &starts {
                    assert_eq!(start["script"], json!(test.root.path().join("bin/claude")));
                }
                let inputs = test.receipts("inputs");
                assert_eq!(inputs.len(), markers.len());
                for (input, marker) in inputs.iter().zip(markers) {
                    assert!(starts.iter().any(|start| start["pid"] == input["pid"]));
                    assert!(input["prompt"].as_str().unwrap().contains(marker));
                }
                for answer in ["result-one9379", "result-two9379", "result-three9379"] {
                    assert_eq!(
                        test.mock
                            .delivered_texts()
                            .iter()
                            .map(|text| text.matches(answer).count())
                            .sum::<usize>(),
                        1,
                        "{answer}"
                    );
                }
                assert_eq!(test.summaries(), 3);
                test.assert_handled();
            },
            WAIT_CAP,
        )
        .await;
    }
}
