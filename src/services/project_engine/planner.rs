use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Error, Result};
use chrono::{DateTime, Utc};
use futures::{Stream, StreamExt, stream};
use serde_json::json;
use uuid::Uuid;

use super::tool::{Runner, pause_restricted};
use super::{ACTOR, Engine, agent, cancel, decision, end, threaded, working};
use crate::config::Config;
use crate::db::projects::events::{Place, record};
use crate::db::projects::items::Priority;
use crate::db::projects::runs::{self, NO_SEAT, Open, Seat};
use crate::db::projects::{self, Control, Project, StopMode, evals};
use crate::domain::bot_role::UtilityBotRole;
use crate::domain::outbound::outbox::OutboxMessage;
use crate::domain::pipeline::{Candidate, Executor, ItemStatus, Outcome, Owner, Run, Stage, State};
use crate::domain::provider::ProviderKind;
use crate::services::cluster::node_registry::list_worker_nodes;
use crate::services::discord::internal_api;
use crate::services::message_outbox::enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx;
use crate::services::provider_usage::{policy, snapshots};

const TEND_LIMIT: Duration = Duration::from_secs(60);
const FINISHED: &str = "SELECT MAX(e.seq) FROM project_events e
     JOIN project_items i ON i.uid = e.item_uid AND i.project_id = $1 AND i.eval IS NULL
     WHERE e.kind = 'item_status' AND e.payload->>'status' = 'done'
       AND EXISTS (SELECT 1 FROM projects WHERE id = $1 AND status = 'active')
       AND NOT EXISTS (SELECT 1 FROM project_items WHERE project_id = $1 AND eval IS NULL
                       AND status NOT IN ('done', 'cancelled'))
     HAVING MAX(e.seq) > COALESCE((SELECT MAX(seq) FROM project_events
                                   WHERE project_id = $1 AND kind = 'project_done'), 0)";

#[derive(Default)]
struct Room {
    slots: usize,
    reviews: usize,
    open: Vec<Run>,
    trusted: BTreeSet<String>,
    danger: Option<u64>,
    paused: Vec<String>,
    resting: BTreeSet<Uuid>,
    capped: BTreeSet<Uuid>,
    online: BTreeSet<String>,
}

pub async fn planner_loop(engine: Engine, wakeups: impl Stream<Item = ()> + Send, most: Duration) {
    let engine = &engine;
    let tick = |config: Arc<Config>| async move { engine.tick(&config).await };
    each_wakeup(wakeups, most, tick).await;
}

pub async fn runner_loop(
    runner: Arc<Runner>,
    wakeups: impl Stream<Item = ()> + Send,
    most: Duration,
) {
    let runner = &runner;
    let round = |config| async move { runner.round(&config).await.map(|(next, _)| next) };
    let called = async |()| Some((runner.called.notified().await, ()));
    let called = stream::unfold((), called);
    each_wakeup(stream::select(wakeups, called), most, round).await;
}

async fn each_wakeup<F: Future<Output = Result<Option<DateTime<Utc>>>>>(
    wakeups: impl Stream<Item = ()> + Send,
    most: Duration,
    act: impl Fn(Arc<Config>) -> F,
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

fn reviewing(run: &Run) -> bool {
    decision::owner_review(run) && run.evidence["limit_review"]["sent"] == true
}

impl Room {
    fn active(&self, run: &Run) -> bool {
        working(run) && !self.parked(run)
    }

    fn parked(&self, run: &Run) -> bool {
        self.resting.contains(&run.id) || self.capped.contains(&run.id)
    }

    fn cap(&mut self, opened: &[Open]) {
        let mut active: HashMap<&str, BTreeSet<Uuid>> = HashMap::new();
        let items = opened.iter().filter(|open| open.item.eval.is_none());
        let runs =
            items.flat_map(|open| open.case.runs.iter().map(move |run| (&open.project, run)));
        for (project, run) in runs.clone() {
            if run.state != State::Reserved && working(run) {
                active.entry(&project.id).or_default().insert(run.item_uid);
            }
        }
        let capped = runs.filter(|(project, run)| {
            let cap = project.max_active_items.max(0) as usize;
            let active = active.entry(&project.id).or_default();
            let reserved = run.state == State::Reserved && self.active(run);
            reserved && !runs::admits(active, cap, run)
        });
        self.capped = capped.map(|(_, run)| run.id).collect();
    }

    fn rests(&self, config: &Config, open: &Open, run: &Run) -> bool {
        let Some(workspace) = open.workspace() else {
            return false;
        };
        let paused = &config.projects.paused_build_nodes;
        let all_paused = if config.cluster.enabled && !workspace.nodes.is_empty() {
            workspace.nodes.iter().all(|node| paused.contains(node))
        } else {
            let mut eligible = self
                .online
                .iter()
                .filter(|node| workspace.nodes.is_empty() || workspace.nodes.contains(*node))
                .peekable();
            eligible.peek().is_some() && eligible.all(|node| paused.contains(node))
        };
        all_paused
            && run.pipeline_revision_id == open.case.revision_id
            && run.owner == Owner::Server
            && run.state == State::Reserved
            && run.node_id.is_none()
            && run.started_at.is_none()
            && run.handle.is_none()
            && run.check_after.is_none()
            && !run.resource_held
            && !threaded(run)
            && pause_restricted(run, Some(&open.case.definition), Some(workspace))
    }

    fn add(&mut self, config: &Config, open: &Open, reserved: impl IntoIterator<Item = Run>) {
        for run in reserved {
            if self.rests(config, open, &run) {
                self.resting.insert(run.id);
            }
            self.reviews += usize::from(reviewing(&run));
            self.open.push(run);
        }
    }

    fn provider(&self, name: &str, lane: bool, makes: bool) -> Result<(), &'static str> {
        if self.paused.iter().any(|by| by == name) {
            return Err("provider_paused");
        }
        let now = Utc::now().timestamp();
        let policy::WorkLine { pct, free_sec } = policy::WORK_LINE;
        let spent = snapshots::is_deferring(name, self.danger, now)
            || makes && snapshots::is_at_work_line(name, pct, free_sec, now);
        if !(lane && name == ProviderKind::Claude.as_str()) && spent {
            return Err("provider_limited");
        }
        Ok(())
    }

    fn admit_review(&mut self, name: &str, run: &Run) -> bool {
        let needed = usize::from(!reviewing(run));
        if self.slots < needed || self.provider(name, false, false).is_err() {
            return false;
        }
        self.slots -= needed;
        self.reviews += needed;
        true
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
        let makes = stage.role() == Some(role) && stage.judges().is_none();
        self.provider(&by.provider, by.lane.is_some(), makes)?;
        let asked = open.item.eval.as_ref().map(|eval| &eval["candidate"]);
        let judged = stage.gate(role, by);
        match asked {
            Some(asked) if *asked != json!(by) => return Err("not_asked"),
            None if judged.is_some_and(|key| !self.trusted.contains(&key)) => {
                return Err("judge_not_evaluated");
            }
            _ => {}
        }
        let held = |run: &&Run| {
            !self.parked(run)
                && (by.lane.is_none()
                    || run.resource_held
                    || run.state == State::Reserved
                    || run.check_after.is_none())
        };
        let taken = self.open.iter().filter(held);
        if let Some(lane) = &by.lane {
            let tool = open.case.tools.get(lane);
            let name = tool.and_then(|by| by.resource.as_ref());
            let used = taken.clone().filter(|run| run.resource.as_ref() == name);
            let seats = name.and_then(|name| limits.resources.get(name));
            if seats.is_some_and(|seats| used.count() >= *seats as usize) {
                return Err("lane_full");
            }
        } else {
            let threads = taken.clone().filter(|run| working(run) && threaded(run));
            if threads.count() + self.reviews >= limits.max_agent_runs as usize {
                return Err("agent_runs_full");
            }
        }
        Ok(taken.filter(|run| run.agent() == Some(by)).count())
    }
}

impl Engine {
    pub async fn tick(&self, config: &Config) -> Result<Option<DateTime<Utc>>> {
        self.tick_with_sleep(config, runs::suspended_ms()).await
    }

    pub(crate) async fn tick_with_sleep(
        &self,
        config: &Config,
        slept: Option<i64>,
    ) -> Result<Option<DateTime<Utc>>> {
        if crate::db::global_stop::current(&self.pool).await?.is_some() {
            return Ok(None);
        }
        runs::name_models(&self.pool).await?;
        let mut opened = runs::live(&self.pool, &config.workspaces).await?;
        for run in opened.iter_mut().flat_map(|open| &mut open.case.runs) {
            let local = run
                .node_id
                .as_deref()
                .is_some_and(|id| id == self.node || id == agent::THREADS);
            if local && run.open() && run.deadline_at.is_some() {
                super::account_sleep(&self.pool, config, run, slept).await?;
            }
        }
        let (offline, online) = self.nodes(config).await?;
        decision::close_ended(&self.pool).await?;
        let mut room = self.room(config, &opened, online).await?;
        let busy = |run: &&Run| run.state != State::Reserved && room.active(run) && threaded(run);
        let busy = room.open.iter().filter(busy).count();
        room.slots = (config.projects.max_agent_runs as usize).saturating_sub(busy + room.reviews);
        let ours = |run: &&Run| {
            run.open() && (run.owner == Owner::Server || run.executor == Executor::Decision)
        };
        for open in &opened {
            for run in open.case.runs.iter().filter(ours) {
                let tended = self.tend(config, open, run, &offline, &mut room);
                let tended = tokio::time::timeout(TEND_LIMIT, tended).await;
                if let Err(error) = tended.map_err(Error::from).flatten() {
                    tracing::warn!(run = %run.id, %error, "project run not advanced");
                }
            }
        }
        let next = self.plan(config, &opened, &mut room).await;
        evals::conclude(&self.pool, &opened).await?;
        let projects = crate::db::projects::list(&self.pool).await?;
        for project in &projects {
            if let Err(error) = self.tell_finished(config, &project.id).await {
                tracing::warn!(project = %project.id, %error, "finished project not told");
            }
        }
        self.close_sessions(&opened, &projects).await?;
        Ok(next)
    }

    async fn tell_finished(&self, config: &Config, id: &str) -> Result<()> {
        let finished = || sqlx::query_scalar::<_, i64>(FINISHED).bind(id);
        if finished().fetch_optional(&self.pool).await?.is_none() {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        let project = crate::db::projects::lock(&mut tx, id).await?;
        let Some(seq) = finished().fetch_optional(&mut *tx).await? else {
            return Ok(());
        };
        let owner = project.asker(&config.workspaces);
        let (_, channel) = agent::parent_of(&self.pool, owner, None).await?;
        let at = Place {
            project: id,
            item: None,
            run: None,
        };
        record(&mut tx, at, "project_done", ACTOR, json!({})).await?;
        let name = &project.name;
        let session = format!("project:{id}:done:{seq}");
        let message = OutboxMessage {
            target: &format!("channel:{channel}"),
            content: &format!("프로젝트 {name}의 모든 일감이 끝났습니다. ({id})"),
            bot: UtilityBotRole::Notify.alias(),
            source: "system",
            reason_code: Some("project_done"),
            session_key: Some(&session),
        };
        enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx(&mut tx, message).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn nodes(&self, config: &Config) -> Result<(BTreeSet<String>, BTreeSet<String>)> {
        let ttl = config.cluster.lease_ttl_secs;
        let nodes = list_worker_nodes(&self.pool, ttl).await;
        let nodes = nodes.map_err(Error::msg)?;
        let of = |status: &str| {
            nodes
                .iter()
                .filter(|node| node["status"] == status)
                .filter_map(|node| node["instance_id"].as_str())
                .map(str::to_owned)
                .collect()
        };
        let online = if config.cluster.enabled {
            of("online")
        } else {
            BTreeSet::from([self.node.clone()])
        };
        Ok((of("offline"), online))
    }

    async fn room(
        &self,
        config: &Config,
        opened: &[Open],
        online: BTreeSet<String>,
    ) -> Result<Room> {
        let mut room = Room {
            online,
            danger: policy::effective_danger_pct_pg(&self.pool).await,
            paused: config.projects.paused_providers.clone(),
            trusted: evals::trusted(&self.pool, &config.projects.judge_eval).await?,
            ..Room::default()
        };
        for open in opened {
            let active = open.case.runs.iter().filter(|run| run.open());
            room.add(config, open, active.cloned());
        }
        room.cap(opened);
        Ok(room)
    }

    async fn tend(
        &self,
        config: &Config,
        open: &Open,
        run: &Run,
        offline: &BTreeSet<String>,
        room: &mut Room,
    ) -> Result<()> {
        if run.executor == Executor::Decision {
            if open.item.eval.is_some() {
                let why = "표본은 사람에게 묻지 않습니다.";
                return end(&self.pool, config, run, Outcome::Cancelled, why).await;
            }
            let admit = |provider: &str| room.admit_review(provider, run);
            return self.tend_decision(config, open, run, admit).await;
        }
        let stopping = open.project.control == Control::Stopping;
        let hurried = stopping && open.project.stop_mode == Some(StopMode::Immediate);
        let stopped = hurried || open.item.status == ItemStatus::Cancelled;
        if stopped && run.evidence["cancel"].is_null() {
            return cancel(&self.pool, config, run).await;
        }
        let full = room.slots == 0 && threaded(run) || room.capped.contains(&run.id);
        let resting = room.resting.contains(&run.id);
        let watched = self.watch(config, open, run, offline, full, resting);
        if watched.await? {
            return Ok(());
        }
        let slots = &mut room.slots;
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
            if open.case.runs.iter().any(|run| room.active(run)) {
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
                runs.filter(|run| room.active(run)).count()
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
        room.add(config, open, reserved);
        room.open
            .iter()
            .any(|run| run.item_uid == open.item.uid && room.active(run))
    }

    async fn close_sessions(&self, opened: &[Open], projects: &[Project]) -> Result<()> {
        for project in projects.iter().filter(|by| by.control == Control::Stopping) {
            let busy = |open: &Open| open.project.id == project.id;
            if opened.iter().any(busy) {
                continue;
            }
            let mut conn = self.pool.acquire().await?;
            let sessions = projects::sessions(&mut conn, &project.id).await?;
            drop(conn);
            for session in sessions {
                if let Err(error) = internal_api::close_session(&session, "project stopped").await {
                    tracing::warn!(project = %project.id, %error, "project session not closed");
                }
            }
            runs::close_down(&self.pool, &project.id).await?;
        }
        Ok(())
    }
}
