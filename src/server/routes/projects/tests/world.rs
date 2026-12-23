use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::Utc;
use futures::future::BoxFuture;
use poise::serenity_prelude::Http;
use tokio::runtime::{Builder, Runtime};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::*;
use crate::config::test_env_lock::acquire_shared_test_env_lock;
use crate::config_live_reload::{TestLiveGuard, install, test_live_guard};
use crate::db::postgres::connect_test_pool_with_max_connections;
use crate::github::GitHubAdapter;
use crate::github::sync::sync_github_issues_for_repo_pg_with_adapter;
use crate::services::discord::decisions::ask_for_run;
use crate::services::discord::pg_wakeup::{Topic, subscribe};
use crate::services::discord::test_fixtures::discord_http::MockDiscord;
use crate::services::project_engine::{Engine, Runner, planner_loop, runner_loop};
use crate::services::routines::discord_port::{
    RoutineBotHttpPort, RoutineBotHttpResult, RoutineInputTarget, RoutineTurnStartOutcome,
    RoutineTurnStartRequest, RoutineTurnStartStatus,
};
use crate::test_support::wait::{WAIT_CAP, poll_within};

const LOOP: &str = include_str!("../../../../../tests/fixtures/pipeline/loop.yaml");
const WORKER: &str = include_str!("../../../../../tests/fixtures/pipeline/worker.py");
const REPO: &str = "Owner/Repo";
pub(super) const PASSED: [&str; 4] = [
    "make passed",
    "check passed",
    "land passed",
    "verify passed",
];
pub(super) struct Turn {
    pub origin: String,
    pub channel: u64,
    pub prompt: String,
}

impl Turn {
    fn after(&self, name: &str) -> &str {
        let mut words = self.prompt.split_whitespace();
        words.find(|word| *word == name).unwrap();
        words.next().unwrap()
    }

    pub fn run(&self) -> String {
        format!("/project-runs/{}", self.after("submit"))
    }
}

struct Bots {
    http: Arc<Http>,
    started: UnboundedSender<Turn>,
    stalled: bool,
}

impl RoutineBotHttpPort for Bots {
    fn resolve<'a>(&'a self, _: &'a str) -> BoxFuture<'a, RoutineBotHttpResult> {
        Box::pin(async { Ok(self.http.clone()) })
    }

    fn input_target<'a>(
        &'a self,
        _: &'a str,
        _: u64,
        _: bool,
    ) -> BoxFuture<'a, anyhow::Result<RoutineInputTarget>> {
        let owner_http = self.http.clone();
        Box::pin(async { Ok(RoutineInputTarget { owner_http }) })
    }

    fn post_notice<'a>(
        &'a self,
        _: &'a RoutineInputTarget,
        _: u64,
        _: String,
    ) -> BoxFuture<'a, anyhow::Result<u64>> {
        Box::pin(async { anyhow::bail!("the engine posts no notices") })
    }

    fn start_agent_turn<'a>(
        &'a self,
        _: &'a RoutineInputTarget,
        request: RoutineTurnStartRequest,
    ) -> BoxFuture<'a, anyhow::Result<RoutineTurnStartOutcome>> {
        Box::pin(async move {
            request.admission.check().await?;
            let (turn_id, status) = (request.origin_id.clone(), RoutineTurnStartStatus::Accepted);
            self.started.send(Turn {
                origin: request.origin_id,
                channel: request.channel_id,
                prompt: request.prompt,
            })?;
            if self.stalled {
                std::future::pending::<()>().await;
            }
            Ok(RoutineTurnStartOutcome { turn_id, status })
        })
    }
}

struct GitHub(Value);

impl GitHubAdapter for GitHub {
    fn is_available(&self) -> bool {
        true
    }

    fn run(&self, _: &[&str]) -> Result<String, String> {
        Err("sub-issues are read through GraphQL".to_owned())
    }

    fn run_async<'a>(
        &'a self,
        _: Vec<String>,
        _: Duration,
        _: String,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async { Ok(self.0.to_string()) })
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
    pub site: Site,
    discord: MockDiscord,
    started: UnboundedSender<Turn>,
    turns: UnboundedReceiver<Turn>,
    pub node: &'static str,
    pub stalled: bool,
    tools: tempfile::TempDir,
    _live: TestLiveGuard,
}

pub(super) fn thread() -> Value {
    json!({"agent": "lab-agent", "provider": "claude"})
}

pub(super) fn headless() -> Value {
    json!({"lane": "lane", "provider": "claude", "model": "claude-opus-5-6", "effort": "max"})
}

pub(super) fn reasons(work: &Value) -> Vec<&str> {
    let failures = work["feedback"].as_array().unwrap().iter();
    let reasons = failures.flat_map(|by| by["reasons"].as_array().unwrap());
    reasons.map(|by| by.as_str().unwrap()).collect()
}

impl World {
    pub async fn open() -> Self {
        let live = test_live_guard(acquire_shared_test_env_lock());
        let tools = tempfile::tempdir().unwrap();
        let worker = tools.path().join("worker.py");
        std::fs::write(&worker, WORKER).unwrap();
        std::fs::set_permissions(&worker, Permissions::from_mode(0o755)).unwrap();
        let mut source: Value = serde_yaml::from_str(LOOP).unwrap();
        source["workspaces"]["lab"]["tools_dir"] = json!(tools.path());
        let site = Site::of(&source).await;
        install((*site.config).clone());
        let threads = AtomicU64::new(5000);
        let discord = MockDiscord::start_with(Arc::new(move |method, path| {
            let id = match path.strip_prefix("/api/v10/channels/")? {
                "4242/threads" => threads.fetch_add(1, Ordering::SeqCst).to_string(),
                known if *method == Method::PATCH => known.to_owned(),
                _ => return None,
            };
            let thread = json!({
                "id": id, "type": 11, "name": "일감", "guild_id": "1234", "parent_id": "4242"});
            Some((200, thread))
        }));
        let (started, turns) = unbounded_channel();
        Self {
            site,
            discord: discord.await,
            started,
            turns,
            node: "here",
            stalled: false,
            tools,
            _live: live,
        }
    }

    pub async fn close(self, server: Server) {
        drop(server);
        self.site.close().await;
    }

    pub fn serve(&self, most: Duration) -> Server {
        let mut runtime = Builder::new_multi_thread();
        let runtime = runtime.worker_threads(2).enable_all().build().unwrap();
        let (url, dir) = (
            self.site.db.database_url.clone(),
            self.tools.path().join("runs"),
        );
        let node = self.node.to_owned();
        let bots = Bots {
            http: self.discord.http.clone(),
            started: self.started.clone(),
            stalled: self.stalled,
        };
        runtime.spawn(async move {
            let pool = connect_test_pool_with_max_connections(&url, "project loops", 4).await;
            let (pool, asking) = (pool.clone().unwrap(), pool.unwrap());
            let woken = || subscribe(&pool, Topic::ProjectEngine).into_stream();
            let engine = Engine {
                pool: pool.clone(),
                bots: Some(Arc::new(bots)),
                post: Box::new(move |question| {
                    let pool = asking.clone();
                    Box::pin(async move { ask_for_run(&pool, question).await })
                }),
            };
            let runner = Runner {
                pool: pool.clone(),
                node,
                dir,
                api: "http://127.0.0.1:8791".to_owned(),
                cancelled: Default::default(),
            };
            let runner = runner_loop(Arc::new(runner), woken(), most);
            tokio::join!(planner_loop(engine, woken(), most), runner);
        });
        Server(Some(runtime))
    }

    pub async fn project(&self, id: &str, writer: Value) {
        self.shaped(id, writer, |_| ()).await;
    }

    pub async fn shaped(&self, id: &str, writer: Value, edit: impl FnOnce(&mut Value)) {
        let mut pipeline = serde_yaml::from_str::<Value>(LOOP).unwrap()["pipeline"].take();
        pipeline["roles"]["writer"] = json!([writer]);
        let project = json!({
            "id": id, "workspace_id": "lab", "name": id, "status": "active", "repo": REPO,
            "umbrella_issue": id.len()});
        let mut body = json!({"project": project, "pipeline": pipeline});
        edit(&mut body);
        self.site.done("POST", "/projects", body).await;
    }

    pub async fn add(&self, project: &str, id: &str, title: &str) {
        let item = json!({
            "id": id, "title": title, "priority": "1",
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
        self.until(&path, "item", |item| item["status"] == status)
            .await
    }

    pub async fn runs(&self, item: &Value) -> Vec<Value> {
        let mut runs = self.site.get("/project-runs").await["runs"].take();
        let runs = runs.as_array_mut().unwrap();
        runs.retain(|run| run["item_uid"] == item["uid"]);
        runs.reverse();
        std::mem::take(runs)
    }

    pub async fn steps(&self, project: &str, id: &str) -> Vec<String> {
        let item = self.status(project, id, "done").await;
        let runs = self.runs(&item).await.into_iter();
        let word = |by: &Value| by.as_str().unwrap_or("open").to_owned();
        runs.map(|run| format!("{} {}", word(&run["stage_id"]), word(&run["outcome"])))
            .collect()
    }

    pub async fn turn(&mut self) -> Turn {
        let next = async || match self.turns.try_recv() {
            Ok(turn) => Ok(turn),
            Err(_) => Err(self.site.get("/project-runs").await.to_string()),
        };
        poll_within(next, WAIT_CAP, "an agent turn").await.unwrap()
    }

    pub async fn write(&self, turn: &Turn) -> Value {
        let work = self.site.get(&turn.run()).await["work"].take();
        let text = [vec!["초안"], reasons(&work)].concat().join(" ");
        let report = json!({"status": "ok", "outputs": {"doc": {"text": text}}});
        let body = json!({"token": turn.after("--token"), "report": report});
        let path = format!("{}/result", turn.run());
        assert_eq!(self.site.done("POST", &path, body).await["accepted"], true);
        work
    }

    pub async fn pass(&mut self, project: &str, id: &str) {
        self.add(project, id, "초안").await;
        let turn = self.turn().await;
        assert!(turn.prompt.contains(id), "{}", turn.prompt);
        self.write(&turn).await;
        assert_eq!(self.steps(project, id).await, PASSED);
        assert!(self.quiet());
    }

    pub fn quiet(&mut self) -> bool {
        self.turns.try_recv().is_err()
    }

    pub fn hold(&self, name: &str) -> PathBuf {
        let hold = self.tools.path().join(format!("{name}.hold"));
        std::fs::write(&hold, "").unwrap();
        hold
    }

    pub async fn called(&self, name: &str, times: usize) -> Vec<Value> {
        let read = async || match self.calls(name) {
            calls if calls.len() < times => Err(format!("{name}: {calls:?}")),
            calls => Ok(calls),
        };
        let calls = poll_within(read, WAIT_CAP, name).await.unwrap();
        assert_eq!(calls.len(), times);
        calls
    }

    pub fn calls(&self, name: &str) -> Vec<Value> {
        let path = self.tools.path().join(format!("{name}.calls"));
        let calls = std::fs::read_to_string(path).unwrap_or_default();
        let calls = calls.lines().map(serde_json::from_str);
        calls.map(Result::unwrap).collect()
    }

    pub async fn sync(&self, state: &str, event: &str, said: &str) {
        let now = Utc::now();
        let child = json!({
            "number": 7, "title": "초안", "body": "## DoD\n- [ ] 눌린다", "state": state,
            "repository": {"nameWithOwner": REPO},
            "labels": {"nodes": [{"name": "priority:P1"}]},
            "comments": {"nodes": [{"createdAt": now, "body": said}]},
            "timelineItems": {"nodes": [
                {"__typename": event, "createdAt": now, "closer": null}]}});
        let issue = json!({"subIssues": {"nodes": [child]}});
        let github = GitHub(json!({"data": {"repository": {"issue": issue}}}));
        let synced =
            sync_github_issues_for_repo_pg_with_adapter(&self.site.pool, REPO, &[], &github);
        synced.await.unwrap();
    }
}
