mod agent;
mod decision;
mod lane;
mod retention;
mod tool;
mod triage;
mod work;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use futures::{Stream, StreamExt};
use serde_json::json;
use sqlx::PgPool;

pub use decision::{PostDecision, Question};
pub use retention::sweep;
pub use tool::Runner;
pub use work::brief;

use crate::config::Config;
use crate::db::projects::items::Priority;
use crate::db::projects::runs::{self, NO_SEAT, Open, Seat};
use crate::db::projects::{Control, StopMode, control, evals};
use crate::domain::pipeline::{Candidate, Executor, ItemStatus, Outcome, Owner, Run, Stage, State};
use crate::error::AppResult;
use crate::services::discord::internal_api;
use crate::services::provider_usage::{policy, snapshots};
use crate::services::routines::discord_port::RoutineBotHttpPort;

const ACTOR: &str = "project-engine";

pub struct Engine {
    pub pool: PgPool,
    pub bots: Option<Arc<dyn RoutineBotHttpPort>>,
    pub post: PostDecision,
}

#[derive(Default)]
struct Room {
    open: Vec<Run>,
    trusted: BTreeSet<String>,
    limited: BTreeSet<String>,
}

type Round<'a> = BoxFuture<'a, AppResult<Option<DateTime<Utc>>>>;

pub async fn planner_loop(engine: Engine, wakeups: impl Stream<Item = ()> + Send, most: Duration) {
    let engine = &engine;
    let tick =
        |config: Arc<Config>| -> Round<'_> { Box::pin(async move { engine.tick(&config).await }) };
    each_wakeup(wakeups, most, tick).await;
}

pub async fn runner_loop(
    runner: Arc<Runner>,
    wakeups: impl Stream<Item = ()> + Send,
    most: Duration,
) {
    let runner = &runner;
    let round = |config: Arc<Config>| -> Round<'_> {
        Box::pin(async move { runner.round(&config).await.map(|(next, _)| next) })
    };
    each_wakeup(wakeups, most, round).await;
}

async fn each_wakeup<'a>(
    wakeups: impl Stream<Item = ()> + Send,
    most: Duration,
    act: impl Fn(Arc<Config>) -> Round<'a>,
) {
    let wakeups = wakeups.fuse();
    tokio::pin!(wakeups);
    loop {
        let next = match crate::config::snapshot() {
            Some(config) => act(config).await.unwrap_or_else(|error| {
                tracing::warn!(%error, "project engine round failed");
                None
            }),
            None => None,
        };
        let wait = next.and_then(|at| (at - Utc::now()).to_std().ok());
        tokio::select! {
            Some(()) = wakeups.next() => {}
            () = tokio::time::sleep(wait.unwrap_or(most).clamp(Duration::from_secs(1), most)) => {}
        }
    }
}

fn excused(run: &Run) -> bool {
    let report = run
        .verdict
        .as_ref()
        .map(|verdict| &verdict.report["status"]);
    run.flagged() && report.is_some_and(|status| status == "exception")
}

fn working(run: &Run) -> bool {
    let called = run.check_after.is_none() || run.resource_held && run.agent().is_some();
    let ours = run.owner == Owner::Server && run.executor != Executor::Decision;
    ours && run.open() && run.state != State::Unknown && called && !excused(run)
}

fn threaded(run: &Run) -> bool {
    run.agent().is_some_and(|by| by.lane.is_none())
}

impl Room {
    fn threads(&self) -> usize {
        self.open
            .iter()
            .filter(|run| working(run) && threaded(run))
            .count()
    }

    fn load(
        &self,
        config: &Config,
        open: &Open,
        stage: &Stage,
        role: &str,
        by: &Candidate,
    ) -> Result<usize, &'static str> {
        let limits = &config.projects;
        if limits.paused_providers.contains(&by.provider) {
            return Err("provider_paused");
        }
        let asked = open.item.eval.as_ref().map(|eval| &eval["candidate"]);
        let judged = stage.gate(role, by);
        match asked {
            Some(asked) if *asked != json!(by) => return Err("not_asked"),
            None if judged.is_some_and(|key| !self.trusted.contains(&key)) => {
                return Err("judge_not_evaluated");
            }
            _ => {}
        }
        if let Some(lane) = &by.lane {
            let name = open
                .case
                .tools
                .get(lane)
                .and_then(|tool| tool.resource.as_ref());
            let taken = self.open.iter().filter(|run| run.resource.as_ref() == name);
            let seats = name.and_then(|name| limits.resources.get(name));
            if seats.is_some_and(|seats| taken.count() >= *seats as usize) {
                return Err("lane_full");
            }
        } else if self.limited.contains(&by.provider) {
            return Err("provider_limited");
        } else if self.threads() >= limits.max_agent_runs as usize {
            return Err("agent_runs_full");
        }
        Ok(self
            .open
            .iter()
            .filter(|run| run.agent() == Some(by))
            .count())
    }
}

impl Engine {
    pub async fn tick(&self, config: &Config) -> AppResult<Option<DateTime<Utc>>> {
        let opened = runs::live(&self.pool, &config.workspaces).await?;
        let offline = self.offline(config).await?;
        decision::close_ended(&self.pool).await?;
        let mut room = self.room(config, &opened).await?;
        let busy = |run: &&Run| run.state != State::Reserved && working(run) && threaded(run);
        let busy = room.open.iter().filter(busy).count();
        let mut slots = (config.projects.max_agent_runs as usize).saturating_sub(busy);
        for open in &opened {
            for run in open
                .case
                .runs
                .iter()
                .filter(|run| run.open() && run.owner == Owner::Server)
            {
                let tended = self.tend(config, open, run, &offline, &mut slots).await;
                if let Err(error) = tended {
                    tracing::warn!(run = %run.id, %error, "project run not advanced");
                }
            }
        }
        let next = self.plan(config, &opened, &mut room).await;
        evals::conclude(&self.pool, &opened).await?;
        self.close_sessions(&opened).await?;
        Ok(next)
    }

    async fn offline(&self, config: &Config) -> AppResult<BTreeSet<String>> {
        let ttl = config.cluster.lease_ttl_secs;
        let nodes = crate::services::cluster::node_registry::list_worker_nodes(&self.pool, ttl);
        let nodes = nodes.await.map_err(crate::error::AppError::database)?;
        let gone = nodes.iter().filter(|node| node["status"] == "offline");
        let gone = gone.filter_map(|node| node["instance_id"].as_str());
        Ok(gone.map(str::to_owned).collect())
    }

    async fn room(&self, config: &Config, opened: &[Open]) -> AppResult<Room> {
        let danger = policy::effective_danger_pct_pg(&self.pool).await;
        let now = Utc::now().timestamp();
        let roles = opened
            .iter()
            .flat_map(|open| open.case.definition.roles.values());
        let providers = roles.flatten().map(|by| &by.provider);
        let limited = providers.filter(|name| snapshots::is_deferring(name, danger, now));
        let runs = opened.iter().flat_map(|open| &open.case.runs);
        Ok(Room {
            limited: limited.cloned().collect(),
            open: runs.filter(|run| run.open()).cloned().collect(),
            trusted: evals::trusted(&self.pool, &config.projects.judge_eval).await?,
        })
    }

    async fn tend(
        &self,
        config: &Config,
        open: &Open,
        run: &Run,
        offline: &BTreeSet<String>,
        slots: &mut usize,
    ) -> AppResult<()> {
        let asks = run.executor == Executor::Decision;
        let stopping = open.project.control == Control::Stopping;
        let parked = run.check_after.is_some() && !run.resource_held;
        let idle = asks || parked || run.state == State::Reserved;
        if stopping && idle || asks && open.item.eval.is_some() {
            let why = "기다리던 것을 거뒀습니다.";
            return end(&self.pool, config, run, Outcome::Cancelled, why).await;
        }
        if asks {
            return self.tend_decision(config, open, run).await;
        }
        let hurried = stopping && open.project.stop_mode == Some(StopMode::Immediate);
        let stopped = hurried || open.item.status == ItemStatus::Cancelled;
        if stopped && run.evidence["cancel"].is_null() {
            return cancel(&self.pool, config, run).await;
        }
        if self.watch(config, open, run, offline, *slots == 0).await? {
            return Ok(());
        }
        match run.agent() {
            Some(by) if by.lane.is_none() => self.tend_thread(config, open, run, by, slots).await,
            _ => Ok(()),
        }
    }

    async fn plan(
        &self,
        config: &Config,
        opened: &[Open],
        room: &mut Room,
    ) -> Option<DateTime<Utc>> {
        let mut next: Option<DateTime<Utc>> = None;
        let mut queues: BTreeMap<&str, Vec<&Open>> = BTreeMap::new();
        let mut seats: HashMap<&str, i32> = HashMap::new();
        let mut order = Vec::new();
        for open in opened.iter().filter(|open| open.item.eval.is_none()) {
            let project = &*open.project.id;
            if open.case.runs.iter().any(working) {
                *seats.entry(project).or_default() += 1;
                order.push(open);
            } else {
                queues.entry(project).or_default().push(open);
            }
        }
        for open in order {
            self.plan_one(config, open, None, true, room, &mut next)
                .await;
        }
        for queue in queues.values_mut() {
            queue.sort_by_key(|open| open.item.pipeline_revision_id.is_none());
            queue.reverse();
        }
        loop {
            let running = |id: &str| {
                let mine = opened.iter().filter(|open| open.project.id == id);
                let uids: BTreeSet<_> = mine.map(|open| open.item.uid).collect();
                let runs = room.open.iter().filter(|run| uids.contains(&run.item_uid));
                runs.filter(|run| working(run)).count()
            };
            let heads = queues.iter().filter_map(|(id, queue)| {
                let open = queue.last()?;
                let full = seats
                    .get(id)
                    .is_some_and(|used| *used >= open.project.max_active_items);
                let urgent = open.item.priority == Some(Priority::Now);
                Some(((full, !urgent, running(id), *id), *open))
            });
            let Some(((full, .., id), open)) = heads.min_by_key(|(rank, _)| *rank) else {
                break;
            };
            queues.get_mut(id)?.pop();
            if self
                .plan_one(config, open, None, !full, room, &mut next)
                .await
            {
                *seats.entry(id).or_default() += 1;
            }
        }
        for open in opened {
            if let Some(eval) = evals::unasked(open) {
                self.plan_one(config, open, Some(eval), true, room, &mut next)
                    .await;
            }
        }
        next
    }

    async fn plan_one(
        &self,
        config: &Config,
        open: &Open,
        only: Option<(&str, &str)>,
        seat: bool,
        room: &mut Room,
        next: &mut Option<DateTime<Utc>>,
    ) -> bool {
        let load =
            |stage: &Stage, role: &str, by: &Candidate| room.load(config, open, stage, role, by);
        let seat = Seat {
            only,
            seat,
            load: &load,
            ..NO_SEAT
        };
        let planned = runs::plan(&self.pool, &config.workspaces, open.item.uid, seat, ACTOR).await;
        let (plan, reserved) = match planned {
            Ok(planned) => planned,
            Err(error) => {
                tracing::warn!(item = %open.item.id, %error, "project item not planned");
                return false;
            }
        };
        self.doubt(config, open, &plan).await;
        for id in &plan.cancel {
            let mut runs = open
                .case
                .runs
                .iter()
                .filter(|run| run.evidence["cancel"].is_null());
            if let Some(run) = runs.find(|run| run.id == *id)
                && let Err(error) = cancel(&self.pool, config, run).await
            {
                tracing::warn!(run = %run.id, %error, "project run not cancelled");
            }
        }
        *next = plan
            .waiting
            .iter()
            .filter_map(|by| by.until)
            .chain(*next)
            .min();
        let seated = reserved.iter().any(working);
        room.open.extend(reserved);
        seated
    }

    async fn close_sessions(&self, opened: &[Open]) -> AppResult<()> {
        let projects = crate::db::projects::list(&self.pool).await?;
        for project in projects.iter().filter(|by| by.control == Control::Stopping) {
            let busy = |open: &Open| open.project.id == project.id;
            if opened.iter().any(busy) {
                continue;
            }
            let mut conn = self.pool.acquire().await?;
            for session in control::sessions(&mut conn, &project.id).await? {
                if let Err(error) = internal_api::close_session(&session, "project stopped").await {
                    tracing::warn!(project = %project.id, %error, "project session not closed");
                }
            }
            drop(conn);
            control::close_down(&self.pool, &project.id).await?;
        }
        Ok(())
    }
}

async fn mark(
    pool: &PgPool,
    config: &Config,
    run: &Run,
    edit: impl FnOnce(&mut Run, DateTime<Utc>),
) -> AppResult<()> {
    let change = |open: &mut Open| {
        let now = open.case.now;
        let mut runs = open.case.runs.iter_mut();
        if let Some(run) = runs.find(|by| by.id == run.id && by.open()) {
            edit(run, now);
        }
        Ok(())
    };
    runs::change(pool, &config.workspaces, run.item_uid, false, ACTOR, change)
        .await
        .map(drop)
}

async fn end(
    pool: &PgPool,
    config: &Config,
    run: &Run,
    outcome: Outcome,
    why: &str,
) -> AppResult<()> {
    let change = |open: &mut Open| Ok(open.case.end(run.id, outcome, why)?);
    runs::change(pool, &config.workspaces, run.item_uid, false, ACTOR, change)
        .await
        .map(drop)
}

async fn cancel(pool: &PgPool, config: &Config, run: &Run) -> AppResult<()> {
    mark(pool, config, run, |run, _| {
        run.evidence["cancel"] = json!(true)
    })
    .await
}
