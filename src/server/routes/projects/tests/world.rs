use std::fs::Permissions;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use axum::Json;
use axum::extract::{Path, State};
use axum::routing::post;
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use poise::serenity_prelude::Http;
use sqlx::PgPool;
use tokio::net::TcpListener;
use tokio::runtime::{Builder, Runtime};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::watch;
use uuid::Uuid;

use super::*;
use crate::config::TestEnvVarGuard;
use crate::config::test_env_lock::{SharedTestEnvLockGuard, acquire_shared_test_env_lock};
use crate::config_live_reload::{TestLiveGuard, install, test_live_guard};
use crate::db::decisions::discussion::{Admission, Source, admit};
use crate::db::decisions::requests::{
    PublicationOutcome, RequestRow, begin_publication, load, settle_publication,
};
use crate::db::postgres::connect_test_pool_with_max_connections;
use crate::db::turns::{TerminalOutcome, TurnReceipt, discord_turn_id, record_turn_receipt};
use crate::github::GitHubAdapter;
use crate::github::sync::sync_projects_with_adapter;
use crate::server::routes::{dispatched_sessions, queue_api};
use crate::services::chat::decisions::followup;
use crate::services::chat::local_api::with_scoped_for_tests;
use crate::services::chat::pg_wakeup::{Topic, subscribe};
use crate::services::chat::test_fixtures::discord_http::{MockDiscord, message_json};
use crate::services::project_engine::planner::{planner_loop, runner_loop};
use crate::services::project_engine::{Engine, tool::Runner};
use crate::services::routines::discord_port::{
    RoutineBotHttpPort, RoutineBotHttpResult, RoutineInputTarget, RoutineNotice,
    RoutineTurnStartOutcome, RoutineTurnStartRequest, RoutineTurnStartStatus,
};
use crate::test_support::wait::{WAIT_CAP, poll_within};

mod cli;

const LOOP: &str = include_str!("../../../../../tests/fixtures/pipeline/loop.yaml");
const WORKER: &str = include_str!("../../../../../tests/fixtures/pipeline/worker.py");
const REPO: &str = "Owner/Repo";
const ASKED: &str = "SELECT request_id FROM decision_requests WHERE stage_run_id = $1";
pub(super) const SOON: Duration = Duration::from_secs(1);
pub(super) const PASSED: [&str; 4] = [
    "make passed",
    "check passed",
    "land passed",
    "verify passed",
];

pub(super) struct Turn {
    pub session: Option<crate::db::projects::runs::ThreadSession>,
    pub origin: String,
    pub metadata: Value,
    pub provider: String,
    pub parent: u64,
    pub channel: u64,
    pub prompt: String,
}

fn agent_of(prompt: &str) -> &str {
    let named = prompt.split("--agent ").nth(1);
    let named = named.and_then(|rest| rest.split_whitespace().next());
    named.unwrap_or("lab-agent")
}

impl Turn {
    pub fn told(&self, command: &str) -> &str {
        let mut quoted = self.prompt.split('`').skip(1).step_by(2);
        quoted.find(|line| line.contains(command)).unwrap()
    }

    pub fn run(&self) -> String {
        let id = self.told("run submit").split_whitespace().nth(4).unwrap();
        format!("/project-runs/{id}")
    }

    pub fn task(&self) -> Value {
        serde_json::from_str(self.prompt.lines().last().unwrap()).unwrap()
    }

    pub fn decision(&self) -> Value {
        let task = self.task();
        let options = task["options"].as_array().unwrap();
        let mut spec = decision(options.len());
        for (i, option) in options.iter().enumerate() {
            spec["options"][i]["key"] = if option["key"].is_null() {
                option["label"].clone()
            } else {
                option["key"].clone()
            };
        }
        spec
    }
}

struct Bots {
    setup_failure: Arc<std::sync::Mutex<Option<&'static str>>>,
    threadless: Arc<AtomicBool>,
    http: Arc<Http>,
    pool: PgPool,
    auto_limit: Arc<AtomicBool>,
    started: UnboundedSender<Turn>,
    reviews: UnboundedSender<Turn>,
    busy: Arc<AtomicBool>,
    held: watch::Sender<bool>,
    stalled: watch::Sender<bool>,
}

impl RoutineBotHttpPort for Bots {
    fn resolve<'a>(&'a self, _: &'a str, _: u64) -> BoxFuture<'a, RoutineBotHttpResult> {
        Box::pin(async {
            Ok(crate::services::chat::routine_delivery::routine_http_target(self.http.clone()))
        })
    }

    fn input_target<'a>(
        &'a self,
        _: &'a str,
        _: u64,
        thread: bool,
    ) -> BoxFuture<'a, anyhow::Result<RoutineInputTarget>> {
        let owner_http = self.http.clone();
        let refused = thread && self.threadless.load(Ordering::SeqCst);
        Box::pin(async move {
            anyhow::ensure!(
                !refused,
                "routine thread does not inherit the parent channel policy"
            );
            Ok(crate::services::chat::routine_delivery::routine_http_target(owner_http))
        })
    }

    fn post_notice<'a>(
        &'a self,
        _: &'a RoutineInputTarget,
        _: u64,
        _: RoutineNotice,
    ) -> BoxFuture<'a, anyhow::Result<u64>> {
        Box::pin(async { anyhow::bail!("the engine posts no notices") })
    }

    fn start_agent_turn<'a>(
        &'a self,
        _: &'a RoutineInputTarget,
        request: RoutineTurnStartRequest,
    ) -> BoxFuture<'a, anyhow::Result<RoutineTurnStartOutcome>> {
        Box::pin(async move {
            let mut held = self.held.subscribe();
            held.wait_for(|held| !held).await?;
            request.admission.check().await?;
            if let Some(reason) = self.setup_failure.lock().unwrap().take() {
                use crate::services::turn_orchestrator::HeadlessTurnStartError;
                return Err(HeadlessTurnStartError::SetupFailed(reason.into()).into());
            }
            anyhow::ensure!(
                !self.busy.swap(false, Ordering::SeqCst),
                "the thread is busy"
            );
            let (turn_id, status) = (request.origin_id.clone(), RoutineTurnStartStatus::Accepted);
            let session = crate::db::projects::runs::thread_session(
                &self.pool,
                (request.channel_id, request.parent_channel_id),
                (agent_of(&request.prompt), &request.provider),
            )
            .await?;
            let turn = Turn {
                session,
                metadata: request.metadata(),
                origin: request.origin_id,
                provider: request.provider,
                parent: request.parent_channel_id,
                channel: request.channel_id,
                prompt: request.prompt,
            };
            if turn.origin.starts_with("project-rule:") {
                self.reviews.send(turn)?;
            } else if turn.origin.starts_with("project-limit:")
                && self.auto_limit.load(Ordering::SeqCst)
            {
                answer_limit(&self.pool, &turn, "escalate", "lab-agent").await?;
            } else {
                self.started.send(turn)?;
            }
            let mut stalled = self.stalled.subscribe();
            stalled.wait_for(|stalled| !stalled).await?;
            Ok(RoutineTurnStartOutcome { turn_id, status })
        })
    }
}

pub fn decision(count: usize) -> Value {
    let options: Vec<_> = (1..=count)
        .map(|i| json!({"label":format!("방법 {i}"),"effect":format!("결과 {i}")}))
        .collect();
    json!({"title":"계속할까요?", "what":"실패했습니다.", "state":"멈췄습니다.",
        "context":"실패했습니다.\n멈췄습니다.\n다음 작업에 필요합니다.\n재시도를 권합니다.",
        "why_now":"다음 작업에 필요합니다.","recommend":"재시도를 권합니다.","options":options})
}

pub async fn answer_limit(
    pool: &PgPool,
    turn: &Turn,
    choice: &str,
    agent: &str,
) -> Result<Value, crate::db::projects::ProjectError> {
    let id = turn.origin.split(':').nth(1).unwrap().parse().unwrap();
    let token = turn.told("run submit").split_whitespace().nth(8);
    let config = crate::config::snapshot().unwrap();
    let report = match choice {
        "retry" => json!({"choice":"retry","reason":"src/a.rs 입력/출력 기준 누락을 보완합니다."}),
        _ => json!({"decision":turn.decision()}),
    };
    let owner = crate::domain::pipeline::digest(&turn.origin);
    crate::services::chat::decisions::project::submit(
        pool, &config, id, agent, token, &report, &owner,
    )
    .await
}

pub(super) async fn finish_turn(
    pool: &PgPool,
    turn: &Turn,
    outcome: TerminalOutcome,
    agent: &str,
    confirmed_at: DateTime<Utc>,
) -> anyhow::Result<String> {
    let turn_id = discord_turn_id(turn.channel, Utc::now().timestamp_micros() as u64);
    let receipt = TurnReceipt {
        turn_id: &turn_id,
        channel_id: &turn.channel.to_string(),
        agent_id: Some(agent),
        provider: &turn.provider,
        session_key: None,
        started_at: None,
        consumed_origin_ids: &[turn.origin.clone()],
        outcome,
        confirmed_at,
    };
    record_turn_receipt(pool, &receipt).await?;
    Ok(turn_id)
}

#[derive(Clone, Copy)]
pub(super) enum CommentFault {
    MissingCursor,
    RepeatedCursor,
    Unreachable,
}

struct GitHub {
    child: Value,
    fault: Option<CommentFault>,
    parent: Option<u64>,
    calls: Mutex<Vec<String>>,
}

impl GitHubAdapter for GitHub {
    fn run_async<'a>(
        &'a self,
        args: Vec<String>,
        _: Duration,
        _: String,
    ) -> BoxFuture<'a, Result<String, String>> {
        let field = |name: &str| {
            let mut args = args.iter();
            let found = args.find_map(|by| by.strip_prefix(name));
            found.unwrap_or_default().to_owned()
        };
        let known = field("number=") != "1";
        let Some(parent) = self.parent.filter(|_| known) else {
            let lost = json!({"errors": [{"message": "try again"}]});
            return Box::pin(async move { Ok(lost.to_string()) });
        };
        let query = field("query=");
        for change in ["addSubIssue", "removeSubIssue"] {
            if query.contains(change) {
                let change = format!("{change} {} {}", field("parent="), field("child="));
                self.calls.lock().unwrap().push(change);
            }
        }
        let parent = json!({"id": format!("I{parent}"), "number": parent});
        let mut child = self.child.clone();
        let listing = query.contains("subIssues(");
        if let Some((_, last)) = query.split_once("comments(last: ") {
            let cap = last
                .split([',', ')'])
                .next()
                .unwrap()
                .parse::<usize>()
                .unwrap();
            let all = child["comments"]["nodes"].as_array().unwrap();
            let end =
                if listing {
                    all.len()
                } else {
                    assert!(query.contains("before: $before"));
                    assert_eq!(field("number="), child["number"].to_string());
                    let repo = format!("{}/{}", field("owner="), field("name="));
                    assert!(repo.eq_ignore_ascii_case(
                        child["repository"]["nameWithOwner"].as_str().unwrap()
                    ));
                    let before = field("before=");
                    self.calls.lock().unwrap().push(before.clone());
                    if matches!(self.fault, Some(CommentFault::Unreachable)) {
                        return Box::pin(async { Err("earlier comments unavailable".to_owned()) });
                    }
                    before.strip_prefix("comment:").unwrap().parse().unwrap()
                };
            let start = end.saturating_sub(cap);
            let mut nodes = all[start..end].to_vec();
            for comment in &mut nodes {
                let comment = comment.as_object_mut().unwrap();
                for (field, requested) in [
                    ("author", "author { __typename login }"),
                    ("authorAssociation", "authorAssociation"),
                ] {
                    if !query.contains(requested) {
                        comment.remove(field);
                    }
                }
            }
            child["comments"] = json!({"nodes": nodes});
            if query.contains("hasPreviousPage") {
                child["comments"]["pageInfo"]["hasPreviousPage"] = json!(start > 0);
            }
            if query.contains("startCursor") {
                let cursor = match self.fault.filter(|_| !listing) {
                    Some(CommentFault::MissingCursor) => None,
                    Some(CommentFault::RepeatedCursor) => Some(field("before=")),
                    _ => (start < end).then(|| format!("comment:{start}")),
                };
                child["comments"]["pageInfo"]["startCursor"] = json!(cursor);
            }
        }
        let issue = if !listing && query.contains("comments(") {
            json!({"comments": child["comments"]})
        } else {
            let children = json!({"pageInfo": {"hasNextPage": false}, "nodes": [child]});
            json!({
                "id": format!("I{}", field("number=")), "parent": parent, "title": "묶음",
                "state": "OPEN", "subIssues": children})
        };
        let reply = json!({"data": {"repository": {"issue": issue}}});
        Box::pin(async move { Ok(reply.to_string()) })
    }
}

pub(super) struct Server(Option<Runtime>);

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}

pub(super) struct World {
    pub setup_failure: Arc<std::sync::Mutex<Option<&'static str>>>,
    pub threadless: Arc<AtomicBool>,
    pub site: Site,
    pub tools: tempfile::TempDir,
    pub node: &'static str,
    pub held: watch::Sender<bool>,
    pub stalled: watch::Sender<bool>,
    pub busy: Arc<AtomicBool>,
    pub auto_limit: Arc<AtomicBool>,
    pub deleted: Arc<AtomicU64>,
    pub parent: Option<u64>,
    pub closer: Value,
    pub closed_as: Value,
    pub event_at: Option<DateTime<Utc>>,
    pub body: &'static str,
    pub discord: MockDiscord,
    started: UnboundedSender<Turn>,
    reviews: UnboundedSender<Turn>,
    turns: UnboundedReceiver<Turn>,
    pub rules: UnboundedReceiver<Turn>,
    pub port: u16,
    _root: TestEnvVarGuard,
    _gh: TestEnvVarGuard,
    _live: TestLiveGuard,
}

fn runner_at(pool: PgPool, node: String, dir: PathBuf, port: u16) -> Arc<Runner> {
    Arc::new(Runner {
        pool,
        node,
        dir,
        api: format!("http://127.0.0.1:{port}"),
        cancelled: Default::default(),
        called: Default::default(),
        launching: Default::default(),
    })
}

pub(super) fn thread() -> Value {
    json!({"agent": "lab-agent", "provider": "claude"})
}

pub(super) fn codex() -> Value {
    json!({"agent": "lab-agent", "provider": "codex", "model": "gpt-6.3-astra", "effort": "high"})
}

pub(super) fn headless() -> Value {
    json!({"tool": "write"})
}

pub(super) fn commits(body: &mut Value) {
    body["pipeline"]["stages"][0]["outputs"]["commit"] = json!("commit");
}

pub(super) fn built() -> Value {
    json!({"status": "ok", "outputs": {"doc": {"text": "초안"}, "commit": "a".repeat(40)}})
}

pub(super) fn draft(id: &str, writer: Value) -> Value {
    let mut pipeline = serde_yaml::from_str::<Value>(LOOP).unwrap()["pipeline"].take();
    if writer["tool"].is_null() {
        pipeline["roles"]["writer"] = json!([writer]);
    } else {
        pipeline["stages"][0]["run"] = writer;
    }
    let project = json!({
        "id": id, "workspace_id": "lab", "name": id, "status": "active", "repo": REPO,
        "umbrella_issue": id.len()});
    json!({"project": project, "pipeline": pipeline})
}

pub(super) fn pending(handle: Value) -> Value {
    json!({"status": "pending", "check_after_s": 1, "handle": handle})
}

pub(super) fn reasons(work: &Value) -> Vec<&str> {
    let failures = work["feedback"].as_array().unwrap().iter();
    let reasons = failures.flat_map(|by| by["reasons"].as_array().unwrap());
    reasons.map(|by| by.as_str().unwrap()).collect()
}

fn id_of(run: &Value) -> Uuid {
    run["id"].as_str().unwrap().parse().unwrap()
}

async fn close_session(State(state): State<AppState>, Path(key): Path<String>) -> Json<Value> {
    let closed = "UPDATE sessions SET status = 'disconnected' WHERE session_key = $1";
    let pool = state.database_pool().unwrap();
    sqlx::query(closed).bind(key).execute(pool).await.unwrap();
    Json(json!({"ok": true}))
}

impl World {
    pub async fn open() -> Self {
        Self::with(|_| ()).await
    }

    pub async fn with(edit: impl FnOnce(&mut Value)) -> Self {
        Self::with_lock(acquire_shared_test_env_lock(), edit).await
    }

    pub async fn with_lock(lock: SharedTestEnvLockGuard, edit: impl FnOnce(&mut Value)) -> Self {
        Self::setup(lock, edit, None).await
    }

    pub async fn with_sessions() -> Self {
        Self::setup(acquire_shared_test_env_lock(), |_| (), Some("here")).await
    }

    #[cfg(target_os = "linux")]
    pub async fn worker_sessions(node: &'static str) -> Self {
        Self::setup(
            acquire_shared_test_env_lock(),
            |s| s["workspaces"]["lab"]["nodes"] = json!([node]),
            Some(node),
        )
        .await
    }

    async fn setup(
        lock: SharedTestEnvLockGuard,
        edit: impl FnOnce(&mut Value),
        sessions: Option<&str>,
    ) -> Self {
        let live = test_live_guard(lock);
        let tools = tempfile::tempdir().unwrap();
        let root = "AGENTDESK_ROOT_DIR";
        let root = TestEnvVarGuard::set_path_after_shared_test_env_lock(root, tools.path());
        let gh = tools.path().join("no-gh");
        let gh = TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_GH_PATH", &gh);
        let worker = tools.path().join("worker.py");
        std::fs::write(&worker, WORKER).unwrap();
        std::fs::set_permissions(&worker, Permissions::from_mode(0o755)).unwrap();
        let mut source: Value = serde_yaml::from_str(LOOP).unwrap();
        source["workspaces"]["lab"]["tools_dir"] = json!(tools.path());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        source["server"] = json!({"port": port});
        edit(&mut source);
        let mut site = Site::of(&source).await;
        let threads = if let Some(node) = sessions {
            site.state.cluster_instance_id = Some(node.into());
            let (shared, registry) =
                crate::services::chat::host_teardown_fixture_test_host::runtime(&site.pool).await;
            crate::services::chat::host_teardown_gate::test_support::allow_channels(
                &shared,
                &[4242],
            )
            .await;
            site.state.health_registry = Some(registry);
            AtomicU64::new(1_479_671_299_669_000_000)
        } else {
            AtomicU64::new(5000)
        };
        install((*site.config).clone());
        let close = if sessions.is_some() {
            post(dispatched_sessions::force_kill_session)
        } else {
            post(close_session)
        };
        let sessions = Router::new()
            .route("/turns/{channel_id}/cancel", post(queue_api::cancel_turn))
            .route(
                "/dispatched-sessions/webhook",
                post(dispatched_sessions::hook_session),
            )
            .route("/sessions/{session_key}/force-kill", close)
            .with_state(site.state.clone());
        site.app = site.app.merge(sessions);
        let api = Router::new()
            .nest("/api", site.app.clone())
            .into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
        let parents = std::sync::Mutex::new(std::collections::HashMap::<String, String>::new());
        let deleted: Arc<AtomicU64> = Arc::default();
        let gone = deleted.clone();
        let posted = Arc::new(AtomicU64::new(900_100));
        let answer = Arc::new(move |method: &Method, path: &str| {
            if path.ends_with("/users/@me") {
                return Some((
                    200,
                    json!({"id":"1","username":"fixture","discriminator":"0001","avatar":null,"bot":true}),
                ));
            }
            if path == "/api/v10/guilds/1234" {
                return Some((
                    200,
                    json!({"id":"1234","name":"home","owner_id":"1","verification_level":0,
                        "default_message_notifications":0,"explicit_content_filter":0,
                        "roles":[],"emojis":[],"features":[],"mfa_level":0,
                        "system_channel_flags":0,"premium_tier":0,"preferred_locale":"ko",
                        "nsfw_level":0,"stickers":[],"premium_progress_bar_enabled":false}),
                ));
            }
            if path == "/api/v10/guilds/1234/members/1" {
                let user = json!({"id":"1","username":"fixture","bot":true});
                return Some((
                    200,
                    json!({"user":user,"roles":[],"deaf":false,"mute":false,"flags":0}),
                ));
            }
            let path = path.strip_prefix("/api/v10/channels/")?;
            if path.ends_with("/messages") {
                return (*method == Method::GET).then(|| (200, json!([])));
            }
            let mut parents = parents.lock().unwrap();
            let (id, kind, parent) = match path.strip_suffix("/threads") {
                Some("4040") => {
                    return Some((
                        403,
                        json!({"code": 50013, "message": "Missing Permissions"}),
                    ));
                }
                Some(parent) => {
                    let thread = threads.fetch_add(1, Ordering::SeqCst).to_string();
                    parents.insert(thread.clone(), parent.to_owned());
                    (thread, 11, Some(parent))
                }
                None if path == gone.load(Ordering::SeqCst).to_string() => {
                    return Some((404, json!({"code": 10003, "message": "Unknown Channel"})));
                }
                None if *method == Method::GET && parents.contains_key(path) => {
                    (path.to_owned(), 11, Some(parents[path].as_str()))
                }
                None if *method == Method::PATCH => (path.to_owned(), 11, Some("4242")),
                None if path == "9000" => (path.to_owned(), 4, None),
                None => (path.to_owned(), 0, Some("9000").filter(|_| path == "4242")),
            };
            let mut channel = json!({
                "id": id, "type": kind, "name": "일감", "guild_id": "1234", "parent_id": parent});
            if kind == 11 {
                channel["thread_metadata"] = json!({
                    "archived":false,"locked":false,"auto_archive_duration":1440,
                    "archive_timestamp":"2026-10-02T00:00:00Z"
                });
            }
            Some((200, channel))
        });
        let discord = MockDiscord::start_with_request(move |method, uri, body| {
            let sent = serde_json::from_slice::<Value>(body).unwrap_or_default();
            let owned = sent["nonce"]
                .as_str()
                .is_some_and(|nonce| nonce.starts_with("agy:"));
            let channel = uri.path().split('/').nth(4).and_then(|id| id.parse().ok());
            std::future::ready(match channel.filter(|_| method == Method::POST && owned) {
                Some(channel) => {
                    let id = posted.fetch_add(1, Ordering::SeqCst);
                    let text = sent["content"].as_str().unwrap_or_default();
                    let at = "2026-10-02T00:00:00+00:00";
                    let mut message = message_json(id, channel, 1, text, at);
                    message["nonce"] = sent["nonce"].clone();
                    message["embeds"] = json!(
                        sent["embeds"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .collect::<Vec<_>>()
                    );
                    Some((200, message))
                }
                None => answer(method, uri.path()),
            })
        });
        let (started, turns) = unbounded_channel();
        let (reviews, rules) = unbounded_channel();
        Self {
            site,
            tools,
            node: "here",
            held: watch::Sender::new(false),
            stalled: watch::Sender::new(false),
            setup_failure: Arc::default(),
            threadless: Arc::default(),
            busy: Arc::default(),
            auto_limit: Arc::new(AtomicBool::new(true)),
            deleted,
            parent: Some(4),
            closer: Value::Null,
            closed_as: Value::Null,
            event_at: None,
            body: "## DoD\n- [ ] 눌린다",
            discord: discord.await,
            started,
            reviews,
            rules,
            turns,
            port,
            _root: root,
            _gh: gh,
            _live: live,
        }
    }

    pub async fn close(self, server: Server) {
        drop(server);
        self.site.close().await;
    }

    pub fn bots(&self) -> Arc<dyn RoutineBotHttpPort> {
        Arc::new(self.bots_with_site_pool())
    }

    fn bots_with_site_pool(&self) -> Bots {
        Bots {
            setup_failure: self.setup_failure.clone(),
            threadless: self.threadless.clone(),
            http: self.discord.http.clone(),
            pool: self.site.pool.clone(),
            auto_limit: self.auto_limit.clone(),
            started: self.started.clone(),
            reviews: self.reviews.clone(),
            busy: self.busy.clone(),
            held: self.held.clone(),
            stalled: self.stalled.clone(),
        }
    }

    pub fn runner(&self) -> Arc<Runner> {
        let (node, dir) = (self.node.to_owned(), self.tools.path().join("runs"));
        runner_at(self.site.pool.clone(), node, dir, self.port)
    }

    pub fn serve(&self, most: Duration) -> Server {
        self.serve_node(most, true)
    }

    pub fn serve_node(&self, most: Duration, planner: bool) -> Server {
        let mut runtime = Builder::new_multi_thread();
        let runtime = runtime.worker_threads(2).enable_all().build().unwrap();
        let (url, port) = (self.site.db.database_url.clone(), self.port);
        let (node, dir) = (self.node.to_owned(), self.tools.path().join("runs"));
        let bots = self.bots_with_site_pool();
        let loops = async move {
            let pool = connect_test_pool_with_max_connections(&url, "project loops", 4).await;
            let pool = pool.unwrap();
            let bots = Bots {
                pool: pool.clone(),
                ..bots
            };
            let woken = || subscribe(&pool, Topic::ProjectEngine).into_stream();
            let engine = Engine {
                agent_ports: crate::server::worker_registry::project_agent_ports(),
                close_decision: crate::services::chat::decisions::project::conclude,
                post_goal: crate::services::chat::decisions::project::POST_GOAL,
                pool: pool.clone(),
                node: node.clone(),
                bots: Some(Arc::new(bots)),
            };
            let runner = runner_at(pool.clone(), node, dir, port);
            let runner = runner_loop(runner, engine.clone(), (woken(), woken()), most);
            if planner {
                tokio::join!(planner_loop(engine, woken(), most), runner);
            } else {
                runner.await;
            }
        };
        runtime.spawn(with_scoped_for_tests(port, None, loops));
        Server(Some(runtime))
    }

    pub fn repository(&self) -> TestEnvVarGuard {
        let path = self.tools.path().join("repo");
        std::fs::create_dir(&path).unwrap();
        for args in [
            "init -b main",
            "config user.name tester",
            "config user.email test@example.org",
            "commit --allow-empty -m base",
            "remote add origin https://github.com/Owner/Repo.git",
        ] {
            git(&path, args);
        }
        TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_REPO_DIR", &path)
    }

    pub async fn project(&self, id: &str, writer: Value) {
        self.shaped(id, writer, |_| ()).await;
    }

    pub async fn shaped(&self, id: &str, writer: Value, edit: impl FnOnce(&mut Value)) {
        let mut body = draft(id, writer);
        edit(&mut body);
        self.site.done("POST", "/projects", body).await;
    }

    pub async fn add(&self, project: &str, id: &str, title: &str) {
        self.rank(project, id, title, "1").await;
    }

    pub async fn rank(&self, project: &str, id: &str, title: &str, priority: &str) {
        let item = json!({
            "id": id, "title": title, "priority": priority,
            "acceptance": [{"id": "done", "text": "된다"}]});
        let path = format!("/projects/{project}/items");
        self.site.done("POST", &path, item).await;
    }

    pub async fn until(&self, path: &str, what: &str, holds: impl Fn(&Value) -> bool) -> Value {
        let read = async || {
            let found = self.site.get(path).await[what].take();
            match holds(&found) {
                true => Ok(found),
                false => Err(format!("{found} {}", self.site.get("/project-runs").await)),
            }
        };
        poll_within(read, WAIT_CAP, path).await.unwrap()
    }

    pub async fn status(&self, project: &str, id: &str, status: &str) -> Value {
        let path = format!("/projects/{project}/items/{id}");
        let reached = |item: &Value| item["status"] == status;
        self.until(&path, "item", reached).await
    }

    pub async fn waits(&self, project: &str, id: &str, reason: &str) -> Value {
        let path = format!("/projects/{project}/items/{id}");
        let waits = |item: &Value| {
            let listed = item["status_reason"]["waiting"].as_array();
            listed.is_some_and(|listed| listed.iter().any(|by| by["reason"] == reason))
        };
        self.until(&path, "item", waits).await
    }

    pub async fn runs(&self, item: &Value) -> Vec<Value> {
        let mut runs = self.site.get("/project-runs").await["runs"].take();
        let runs = runs.as_array_mut().unwrap();
        runs.retain(|run| run["item_uid"] == item["uid"]);
        runs.reverse();
        std::mem::take(runs)
    }

    pub async fn trace(&self, project: &str, id: &str, status: &str) -> Vec<String> {
        let item = self.status(project, id, status).await;
        let runs = self.runs(&item).await.into_iter();
        let word = |by: &Value| by.as_str().unwrap_or("open").to_owned();
        runs.map(|run| format!("{} {}", word(&run["stage_id"]), word(&run["outcome"])))
            .collect()
    }

    pub async fn steps(&self, project: &str, id: &str) -> Vec<String> {
        self.trace(project, id, "done").await
    }

    pub async fn told(&self, notices: &[(&str, &str)]) {
        let read = async || {
            let rows = "SELECT target, content FROM message_outbox
                        WHERE reason_code = 'project_done' ORDER BY id";
            let rows = sqlx::query_as::<_, (String, String)>(rows).fetch_all(&self.site.pool);
            let rows = rows.await.unwrap();
            let ours = |((target, content), (channel, id)): (&(String, String), &(&str, &str))| {
                *target == format!("channel:{channel}") && content.contains(id)
            };
            let all = rows.len() == notices.len() && rows.iter().zip(notices).all(ours);
            all.then_some(()).ok_or_else(|| format!("{rows:?}"))
        };
        poll_within(read, WAIT_CAP, "one notice for each project")
            .await
            .unwrap();
    }

    pub async fn question(&self, project: &str, id: &str) -> Value {
        let item = self.status(project, id, "needs_decision").await;
        let asks = |run: &Value| run["outcome"].is_null() && run["executor"]["type"] == "decision";
        let runs = self.runs(&item).await;
        let run = runs.into_iter().rfind(asks).unwrap();
        let stored = async || {
            let stored = sqlx::query_scalar::<_, Uuid>(ASKED).bind(id_of(&run));
            let stored = stored.fetch_optional(&self.site.pool).await.unwrap();
            stored.ok_or_else(|| "not stored".to_owned())
        };
        poll_within(stored, WAIT_CAP, "a stored question")
            .await
            .unwrap();
        run
    }

    async fn asked(&self, run: &Value) -> Uuid {
        let asked = sqlx::query_scalar(ASKED).bind(id_of(run));
        let asked: Vec<Uuid> = asked.fetch_all(&self.site.pool).await.unwrap();
        let [id] = asked[..] else { panic!("{asked:?}") };
        id
    }

    pub async fn request(&self, run: &Value) -> RequestRow {
        let request = load(&self.site.pool, self.asked(run).await).await;
        request.unwrap().unwrap()
    }

    pub async fn assert_result(&self, id: Uuid, effect: &str) {
        let pool = &self.site.pool;
        let request = load(pool, id).await.unwrap().unwrap();
        assert!(request.selected_at.is_some() && request.closed_at.is_some());
        let result = request.conclusion.unwrap();
        assert!(!result.contains(&id.to_string()) && !result.contains(&request.title));
        assert!(
            result.contains(effect) && result.lines().count() == 1,
            "{result}"
        );
        let messages: Vec<String> =
            sqlx::query_scalar("SELECT content FROM message_outbox WHERE target=$1")
                .bind(format!("decision:{id}"))
                .fetch_all(pool)
                .await
                .unwrap();
        assert_eq!(messages, [format!("이렇게 처리했어요: {result}")]);
    }

    pub async fn choose(&self, run: &Value, choice: &str) -> Admission {
        let mut options = run["input"]["ask"]["options"].as_array().unwrap().iter();
        let named = |by: &Value| by["key"].as_str().unwrap().starts_with(choice);
        let ordinal = options.position(named).unwrap() as i16 + 1;
        let (pool, request) = (&self.site.pool, self.request(run).await);
        let input = Source::Dashboard {
            idempotency_key: None,
        };
        let said = admit(pool, &request, (1, input), Some(&[ordinal]), "").await;
        said.unwrap()
    }

    pub async fn decide(&self, run: &Value, choice: Option<&str>) {
        let (pool, id) = (&self.site.pool, self.asked(run).await);
        assert!(begin_publication(pool, id, 1, 1, 1, &[]).await.unwrap());
        let posted = match choice {
            Some(_) => PublicationOutcome::Disabled {
                thread_id: id.as_u64_pair().1,
                message_id: 1,
            },
            None => PublicationOutcome::Rejected("the forum is gone"),
        };
        assert!(settle_publication(pool, id, posted).await.unwrap());
        if let Some(choice) = choice {
            let said = self.choose(run, choice).await;
            assert!(matches!(said, Admission::Recorded(_)), "{said:?}");
        }
    }

    pub async fn dismiss(&self, run: &Value) {
        let (pool, id) = (&self.site.pool, self.asked(run).await);
        let owner = "SELECT capability_sha256 FROM decision_requests WHERE request_id = $1";
        let owner = sqlx::query_scalar(owner).bind(id).fetch_one(pool).await;
        let owner: String = owner.unwrap();
        let closed = followup::close(pool, (id, &owner), "고르지 않음").await;
        assert!(closed.unwrap());
    }

    pub async fn sql(&self, change: &'static str, run: &Value) {
        let change = sqlx::query(change).bind(id_of(run));
        let changed = change.execute(&self.site.pool).await.unwrap();
        assert_eq!(changed.rows_affected(), 1);
    }

    pub async fn channels(&self, channels: Value) {
        sqlx::query("UPDATE agents SET provider_channels = $1 WHERE id = 'lab-agent'")
            .bind(channels)
            .execute(&self.site.pool)
            .await
            .unwrap();
    }

    pub async fn answer_limit(&self, turn: &Turn, choice: &str) {
        answer_limit(&self.site.pool, turn, choice, "lab-agent")
            .await
            .unwrap();
    }

    pub async fn turn(&mut self) -> Turn {
        let next = async || match self.turns.try_recv() {
            Ok(turn) => Ok(turn),
            Err(_) => Err(self.site.get("/project-runs").await.to_string()),
        };
        poll_within(next, WAIT_CAP, "an agent turn").await.unwrap()
    }

    pub fn try_turn(&mut self) -> Result<Turn, String> {
        self.turns.try_recv().map_err(|error| error.to_string())
    }

    pub fn quiet(&mut self) -> bool {
        self.try_turn().is_err()
    }

    pub fn file(&self, name: &str, text: &str) -> String {
        let path = self.tools.path().join(name);
        let draft = path.with_extension("draft");
        std::fs::write(&draft, text).unwrap();
        std::fs::rename(draft, &path).unwrap();
        path.to_str().unwrap().to_owned()
    }

    pub async fn record_model(&self, turn: &Turn, model: &str) {
        let said = "INSERT INTO session_transcripts (turn_id, events_json) VALUES ($1, $2)";
        let said = sqlx::query(said).bind(&turn.origin);
        let said = said.bind(json!([{"kind": "assistant", "model": model}]));
        said.execute(&self.site.pool).await.unwrap();
    }

    pub async fn leave(&self, turn: &Turn) {
        self.finish_turn(turn, TerminalOutcome::Completed).await;
    }

    pub async fn finish_turn(&self, turn: &Turn, outcome: TerminalOutcome) -> String {
        finish_turn(&self.site.pool, turn, outcome, "lab-agent", Utc::now())
            .await
            .unwrap()
    }

    pub fn flag(&self, name: &str) {
        self.file(name, "");
    }

    pub fn answers(&self, name: &str, answer: &Value) {
        self.file(&format!("{name}.answer"), &answer.to_string());
    }

    pub fn lift(&self, name: &str) {
        std::fs::remove_file(self.tools.path().join(name)).unwrap();
    }

    pub fn calls(&self, name: &str) -> Vec<Value> {
        let path = self.tools.path().join(format!("{name}.calls"));
        let calls = std::fs::read_to_string(path).unwrap_or_default();
        let calls = calls.lines().map(serde_json::from_str);
        calls.map(Result::unwrap).collect()
    }

    pub async fn reached(&self, name: &str, times: usize) -> Vec<Value> {
        let read = async || match self.calls(name) {
            calls if calls.len() < times => Err(format!("{name}: {calls:?}")),
            calls => Ok(calls),
        };
        poll_within(read, WAIT_CAP, name).await.unwrap()
    }

    pub async fn called(&self, name: &str, times: usize) -> Vec<Value> {
        let calls = self.reached(name, times).await;
        assert_eq!(calls.len(), times, "{name}");
        calls
    }

    pub async fn sync(&self, state: &str, event: &str, said: &str) -> Vec<String> {
        let comment = json!({"body": said, "authorAssociation": "OWNER",
            "author": {"__typename": "User", "login": "owner"}});
        self.sync_comments(state, event, vec![comment], None).await
    }

    pub async fn sync_comments(
        &self,
        state: &str,
        event: &str,
        mut comments: Vec<Value>,
        fault: Option<CommentFault>,
    ) -> Vec<String> {
        let now = Utc::now();
        for comment in &mut comments {
            if comment["createdAt"].is_null() {
                comment["createdAt"] = json!(now);
            }
        }
        let at = self.event_at.unwrap_or(now);
        let child = json!({
            "number": 7, "title": "초안", "body": self.body, "state": state, "stateReason": self.closed_as,
            "repository": {"nameWithOwner": REPO},
            "labels": {"nodes": [{"name": "priority:P1"}]}, "assignees": {"nodes": []},
            "closedByPullRequestsReferences": {"nodes": []}, "mentions": {"nodes": []},
            "comments": {"nodes": comments},
            "timelineItems": {"nodes": [
                {"__typename": event, "createdAt": at, "closer": self.closer}]}});
        let github = GitHub {
            child,
            fault,
            parent: self.parent,
            calls: Mutex::default(),
        };
        let workspaces = &self.site.config.workspaces;
        sync_projects_with_adapter(&self.site.pool, workspaces, None, &github).await;
        github.calls.into_inner().unwrap()
    }
}

pub(super) fn git(path: impl AsRef<std::path::Path>, args: &str) -> String {
    let out = crate::services::git::GitCommand::new()
        .repo(path)
        .args(args.split_whitespace())
        .run_output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}
