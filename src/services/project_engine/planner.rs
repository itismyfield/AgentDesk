use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Error, Result};
use chrono::{DateTime, Utc};
use futures::{Stream, StreamExt, stream};
use serde_json::{Value, json};
use uuid::Uuid;

use super::tell::page;
use super::tool::{Runner, pause_restricted};
use super::triage::Held;
use super::{ACTOR, Engine, agent, cancel, decision, end, work};
use crate::config::{Config, WorkspaceConfig};
use crate::db::dispatched_sessions::hosted_execution::thread_unoccupied;
use crate::db::message_outbox::{LoginRecovery, send_once};
use crate::db::projects::events::record;
use crate::db::projects::runs::{self, Open, Seat};
use crate::db::projects::{self, Control, Project, evals};
use crate::domain::outbound::outbox::CardNotice;
use crate::domain::pipeline::{
    Candidate, Executor, ItemStatus, Kind, Outcome, PickOrder, PickRequest, Picked, Priority, Run,
    Stage, State, StopMode, WaitReason as W,
};
use crate::services::cluster::{machine_resources::strained, node_registry::list_worker_nodes};
use crate::services::org_schema::{project_account, project_accounts_enabled};
use crate::services::provider_usage::{policy, snapshots::refresh_provider_pressure_from_db};
use crate::services::routines::provider_choice::ProviderRouteError;

const TEND_LIMIT: Duration = Duration::from_secs(60);
pub(crate) const PROJECT_STOP: &str = "project stopped";
type ChannelProfiles = Result<Option<Vec<String>>, W>;
type CloseRefusals = BTreeMap<(String, i64, String), String>;
pub(super) const FINISHED: &str = "SELECT e.seq, i.title FROM project_events e
     JOIN project_items i ON i.uid = e.item_uid AND i.project_id = $1 AND i.eval IS NULL
     WHERE e.kind = 'item_status' AND e.payload->>'status' = 'done'
       AND EXISTS (SELECT 1 FROM projects WHERE id = $1 AND status = 'active')
       AND NOT EXISTS (SELECT 1 FROM project_items WHERE project_id = $1 AND eval IS NULL
                       AND status NOT IN ('done', 'cancelled'))
       AND e.seq > COALESCE((SELECT MAX(seq) FROM project_events
                             WHERE project_id = $1 AND kind = 'project_done'), 0)
     ORDER BY e.seq DESC LIMIT 1";

const PICK_TIMEOUT: Duration = Duration::from_secs(5);
const PICK_REASON_LIMIT: usize = 500;
type Picks = BTreeMap<PickRequest, Option<Picked>>;

async fn pick_provider(argv: &[String], item: &str, ask: &PickRequest) -> Option<Picked> {
    use crate::domain::provider::ProviderKind;
    if item.starts_with('-') {
        return None;
    }
    let mut args = vec![ask.role, ask.difficulty, "--key", item];
    if let Some(writer) = &ask.writer {
        args.extend(["--writer", writer.as_str()]);
    }
    let out = pick_order_command(argv, &args).await?;
    let out = String::from_utf8_lossy(&out);
    let mut lines = out.lines();
    let mut tokens = lines.next()?.split_whitespace();
    let provider = ProviderKind::from_str(tokens.next()?)?;
    let valid = |token: &&str| {
        !token.is_empty() && !token.starts_with('-') && !token.contains(char::is_whitespace)
    };
    let model = tokens.next().filter(valid).map(str::to_owned);
    let effort = tokens.next().filter(valid).map(str::to_owned);
    let reason = lines.map(str::trim).find(|line| !line.is_empty());
    let reason = reason.map(|line| {
        let line = crate::utils::redact::redact_known_secrets(line);
        line.chars().take(PICK_REASON_LIMIT).collect()
    });
    Some(Picked {
        provider,
        model,
        effort,
        reason,
    })
}

async fn pick_order_command(argv: &[String], request: &[&str]) -> Option<Vec<u8>> {
    use crate::services::process::{
        GroupStop, capture_group_output, configure_child_process_group,
    };
    use std::process::{Command, Stdio};
    let (program, args) = argv.split_first()?;
    if program.trim().is_empty() {
        return None;
    }
    #[cfg(windows)]
    if std::path::Path::new(program)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("bat") || ext.eq_ignore_ascii_case("cmd"))
    {
        return None;
    }
    let mut command = Command::new(program);
    command
        .args(args)
        .args(request)
        .env_clear()
        .envs(
            [
                "PATH",
                "HOME",
                "USER",
                "LOGNAME",
                "USERPROFILE",
                "SystemRoot",
                "TEMP",
                "TMP",
            ]
            .into_iter()
            .filter_map(|key| std::env::var_os(key).map(|value| (key, value))),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_child_process_group(&mut command);
    let deadline = std::time::Instant::now() + PICK_TIMEOUT;
    let task = tokio::task::spawn_blocking(move || {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return None;
        }
        let child = command.spawn().ok()?;
        let out = capture_group_output(
            child,
            deadline.saturating_duration_since(std::time::Instant::now()),
            4096,
            || false,
        )
        .ok()?;
        if out.stop != GroupStop::Exited || !out.status.success() || out.capture_incomplete {
            return None;
        }
        Some(out.stdout.bytes)
    });
    tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), task)
        .await
        .ok()?
        .ok()?
}

#[derive(Default)]
struct Slots {
    each: usize,
    left: BTreeMap<String, usize>,
    strained: BTreeSet<String>,
}

impl Slots {
    fn on(&mut self, node: &str) -> &mut usize {
        let initial = if node.starts_with("cloud:") {
            0
        } else {
            self.each
        };
        self.left.entry(node.to_owned()).or_insert(initial)
    }

    fn free(&self, node: &str) -> usize {
        let initial = if node.starts_with("cloud:") {
            0
        } else {
            self.each
        };
        self.left.get(node).copied().unwrap_or(initial)
    }

    fn startable(&self, node: &str) -> usize {
        if self.strained.contains(node) {
            0
        } else {
            self.free(node)
        }
    }

    fn take(&mut self, node: &str) {
        let left = self.on(node);
        *left = left.saturating_sub(1);
    }

    fn roomiest<'a>(&self, nodes: &'a [String]) -> Option<&'a String> {
        let free = nodes.iter().filter(|node| self.startable(node) > 0);
        free.min_by_key(|node| {
            (
                !node.starts_with("cloud:"),
                std::cmp::Reverse(self.startable(node)),
            )
        })
    }
}

#[derive(Clone, Copy, Default, Eq, Ord, PartialEq, PartialOrd)]
enum LoginEvidence {
    #[default]
    Retry,
    Unrefused,
    Verified,
}

type LoginSubject<'a> = (&'a Candidate, &'a str);

#[derive(Default)]
struct LoginHistory<'a> {
    missing: Option<LoginSubject<'a>>,
    latest: Option<(DateTime<Utc>, Option<LoginSubject<'a>>)>,
    verified: bool,
}

#[derive(Default)]
struct Room {
    next_wake: Option<DateTime<Utc>>,
    slots: Slots,
    reviews: usize,
    open: Vec<Run>,
    trusted: BTreeSet<String>,
    routes: BTreeMap<(String, String), ChannelProfiles>,
    credentials: BTreeMap<(String, String), Result<BTreeSet<String>, W>>,
    refused: BTreeMap<(String, String), bool>,
    project_accounts: BTreeMap<bool, Result<(), W>>,
    leader: String,
    picking: BTreeMap<Uuid, usize>,
    homes: BTreeMap<Uuid, Vec<String>>,
    danger: Option<u64>,
    paused: Vec<String>,
    resting: BTreeSet<Uuid>,
    capped: BTreeSet<Uuid>,
    online: BTreeSet<String>,
    strained: BTreeSet<String>,
}

pub async fn planner_loop(engine: Engine, wakeups: impl Stream<Item = ()> + Send, most: Duration) {
    refresh_provider_pressure_from_db(&engine.pool).await;
    let engine = &engine;
    let tick = |mut refusals, config: Arc<Config>| async move {
        let next = Box::pin(engine.plan_tick(&config, &mut refusals)).await;
        (refusals, next)
    };
    each_wakeup(wakeups, most, CloseRefusals::new(), tick).await;
}

pub async fn runner_loop(
    runner: Arc<Runner>,
    engine: Engine,
    wakeups: (impl Stream<Item = ()> + Send, impl Stream<Item = ()> + Send),
    most: Duration,
) {
    let (runner, engine) = (&runner, &engine);
    let round = |(), config| async move { ((), runner.round(&config).await.map(|(next, _)| next)) };
    let deliver = |(), config: Arc<Config>| async move {
        if let Err(error) = engine.record_progress().await {
            tracing::warn!(%error, "session progress not recorded");
        }
        ((), engine.deliver(&config).await.map(|_| None))
    };
    let called = async |()| Some((runner.called.notified().await, ()));
    let called = stream::unfold((), called);
    tokio::join!(
        each_wakeup(stream::select(wakeups.0, called), most, (), round),
        each_wakeup(wakeups.1, most, (), deliver),
    );
}

async fn each_wakeup<S, F>(
    wakeups: impl Stream<Item = ()> + Send,
    most: Duration,
    mut state: S,
    act: impl Fn(S, Arc<Config>) -> F,
) where
    F: Future<Output = (S, Result<Option<DateTime<Utc>>>)> + Send,
{
    let wakeups = wakeups.fuse();
    tokio::pin!(wakeups);
    loop {
        let next = match crate::config::snapshot() {
            Some(config) => {
                let (updated, result) = act(state, config).await;
                state = updated;
                result.unwrap_or_else(|error| {
                    tracing::warn!(%error, "project engine round failed");
                    None
                })
            }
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
    decision::owner_review(run) && decision::review_thread(run).is_some()
}

fn worker_handles(run: &Run) -> bool {
    run.evidence["cancel"] == true
        || run.evidence["lane_role"].is_string()
        || run.evidence["turn_id"].is_null() && !agent::postponed(run)
        || run.evidence["project_profile"].is_string() && run.check_after.is_none()
}

fn assigned(run: &Run) -> bool {
    run.state != State::Reserved || (run.node_id.is_some() && run.agent().is_some())
}

impl Room {
    fn active(&self, run: &Run) -> bool {
        run.occupies_item_seat() && !self.parked(run)
    }

    fn parked(&self, run: &Run) -> bool {
        if run.cloud().is_some() && run.state != State::Reserved {
            return false;
        }
        self.resting.contains(&run.id)
            || run.waiting_resource().is_some()
            || self.capped.contains(&run.id)
            || run.state == State::Reserved
                && run.agent().is_some()
                && (run.evidence["error"].is_string() && run.evidence["error_at"].is_null()
                    || run.evidence["worktree_dir_missing"].is_string())
    }

    fn cap(&mut self, opened: &[Open]) {
        let mut active: HashMap<&str, BTreeSet<Uuid>> = HashMap::new();
        let items = opened.iter().filter(|open| open.item.eval.is_none());
        let runs =
            items.flat_map(|open| open.case.runs.iter().map(move |run| (&open.project, run)));
        for (project, run) in runs.clone() {
            if assigned(run) && self.active(run) {
                active.entry(&project.id).or_default().insert(run.item_uid);
            }
        }
        let capped = runs.filter(|(project, run)| {
            let cap = project.max_active_items.max(0) as usize;
            let active = active.entry(&project.id).or_default();
            let reserved = !assigned(run) && self.active(run);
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
            let mut eligible = self.eligible(workspace).peekable();
            eligible.peek().is_some() && eligible.all(|node| paused.contains(node))
        };
        all_paused
            && run.pipeline_revision_id == open.case.revision_id
            && run.state == State::Reserved
            && run.node_id.is_none()
            && run.started_at.is_none()
            && run.handle.is_none()
            && run.check_after.is_none()
            && !run.resource_held
            && pause_restricted(run, Some(workspace))
    }

    fn eligible<'a>(&'a self, by: &'a WorkspaceConfig) -> impl Iterator<Item = &'a String> {
        let listed = |node: &&String| by.nodes.is_empty() || by.nodes.contains(*node);
        self.online.iter().filter(listed)
    }

    fn held_by_load(&self, run: &Run, homes: &[String]) -> bool {
        run.state == State::Reserved
            && run.node_id.is_none()
            && run.agent().is_some()
            && self.slots.roomiest(homes).is_none()
            && homes.iter().any(|node| self.strained.contains(node))
    }

    fn add(&mut self, config: &Config, open: &Open, reserved: impl IntoIterator<Item = Run>) {
        for run in reserved {
            if self.rests(config, open, &run) {
                self.resting.insert(run.id);
            }
            self.reviews += usize::from(reviewing(&run));
            if run.agent().is_some() && !assigned(&run) {
                let homes = self.homes(open, &run);
                let homes = homes.unwrap_or_else(|_| self.physical_hosts(open));
                self.homes.insert(run.id, homes);
            }
            self.open.push(run);
        }
    }

    fn provider(&self, name: &str, stage: Option<(bool, bool)>) -> Result<(), W> {
        if self.paused.iter().any(|by| by == name) {
            return Err(W::ProviderPaused);
        }
        let (routed, makes) = stage.unwrap_or_default();
        if stage.is_some() && name == "claude" && !self.project_accounts.is_empty() {
            return Ok(());
        }
        let now = Utc::now().timestamp();
        if crate::services::provider_usage::snapshots::project_reset(
            name,
            routed,
            makes,
            self.danger,
            now,
        )
        .is_some()
        {
            return Err(W::ProviderLimited);
        }
        Ok(())
    }

    fn admit_review(&mut self, name: &str, needed: usize) -> bool {
        if self.slots.startable(&self.leader) < needed || self.provider(name, None).is_err() {
            return false;
        }
        *self.slots.on(&self.leader) -= needed;
        self.reviews += needed;
        true
    }

    fn spare(&self, config: &Config, planned: bool) -> Slots {
        let mut slots = Slots {
            each: config.projects.max_agent_runs as usize,
            left: config
                .workspaces
                .values()
                .flat_map(|workspace| workspace.clouds.iter())
                .map(|(name, cloud)| (format!("cloud:{name}"), cloud.seats as usize))
                .collect(),
            strained: self.strained.clone(),
            ..Slots::default()
        };
        let busy = |run: &&Run| run.agent().is_some() && self.active(run);
        let (settled, waiting): (Vec<_>, Vec<_>) =
            self.open.iter().filter(busy).partition(|run| assigned(run));
        for run in settled {
            let node = run.node_id.as_deref();
            let node = node.filter(|node| *node != agent::THREADS);
            slots.take(node.unwrap_or(&self.leader));
        }
        for _ in 0..self.reviews {
            slots.take(&self.leader);
        }
        if planned {
            let waiting = waiting.into_iter().map(|run| (&run.id, 1));
            let picking = self.picking.iter().map(|(item, count)| (item, *count));
            for (id, count) in waiting.chain(picking) {
                let homes = self.homes.get(id).map_or(&[][..], Vec::as_slice);
                for _ in 0..count {
                    if let Some(node) = slots.roomiest(homes) {
                        slots.take(node);
                    }
                }
            }
        }
        slots
    }

    fn physical_hosts(&self, open: &Open) -> Vec<String> {
        let listed = open.workspace().map_or(&[][..], |by| &by.nodes);
        if listed.is_empty() {
            return (!self.leader.starts_with("cloud:"))
                .then(|| self.leader.clone())
                .into_iter()
                .collect();
        }
        let online = listed
            .iter()
            .filter(|node| !node.starts_with("cloud:") && self.online.contains(*node));
        let online: Vec<_> = online.cloned().collect();
        if online.is_empty() {
            listed
                .iter()
                .filter(|node| !node.starts_with("cloud:"))
                .cloned()
                .collect()
        } else {
            online
        }
    }

    fn hosts(&self, open: &Open) -> Vec<String> {
        let mut hosts = self.physical_hosts(open);
        if let Some(workspace) = open.workspace() {
            hosts.extend(workspace.clouds.keys().map(|name| format!("cloud:{name}")));
        }
        hosts
    }

    fn available(&self, node: &str) -> bool {
        node.starts_with("cloud:") || self.online.contains(node)
    }

    fn homes(&self, open: &Open, run: &Run) -> Result<Vec<String>, W> {
        let listed = open.workspace().map_or(0, |by| by.nodes.len());
        let clouds = open.workspace().is_some_and(|by| !by.clouds.is_empty());
        let Some(by) = run.agent().filter(|_| listed > 1 || clouds) else {
            return Ok(self.physical_hosts(open));
        };
        let stage = open.case.definition.stage(&run.stage_id);
        let work = run.kind == Kind::Work && run.evidence["cancel"] != true;
        let makes = run.kind == Kind::Work && stage.is_some_and(|stage| stage.judges().is_none());
        let stage = stage.filter(|_| work);
        let homes = self
            .login(open, by, makes, stage, Some(run))
            .map(|(homes, _)| homes);
        if listed <= 1 && !clouds {
            return Ok(self.physical_hosts(open));
        }
        homes
    }

    fn settle(&mut self, run: Uuid, node: Option<String>) {
        if let Some(node) = &node {
            self.slots.take(node);
        }
        if let Some(run) = self.open.iter_mut().find(|by| by.id == run) {
            run.node_id = node;
        }
    }

    fn load(
        &self,
        config: &Config,
        open: &Open,
        stage: &Stage,
        role: &str,
        by: &Candidate,
    ) -> Result<usize, W> {
        let asked = open.item.eval.as_ref().map(|eval| &eval["candidate"]);
        if asked.is_some_and(|asked| *asked != json!(by)) {
            return Err(W::NotAsked);
        }
        let makes = stage.role() == Some(role) && stage.judges().is_none();
        let code = stage.role() == Some(role) && open.case.definition.code_stage(stage);
        let judged = stage.gate(role, by);
        let judged = judged.filter(|_| !open.case.definition.judges_commit(stage, role));
        if asked.is_none() && judged.is_some_and(|key| !self.trusted.contains(&key)) {
            return Err(W::JudgeNotEvaluated);
        }
        let cloud_stage = Some(stage).filter(|stage| stage.role() == Some(role));
        let (homes, _) = self.login(open, by, makes, cloud_stage, None)?;
        self.provider(&by.provider, Some((code, makes)))?;
        if self.spare(config, true).roomiest(&homes).is_none() {
            let strained = homes.iter().any(|node| self.strained.contains(node));
            return Err(if strained {
                W::NodeStrained
            } else {
                W::AgentRunsFull
            });
        }
        let taken = self.open.iter().filter(|run| !self.parked(run));
        Ok(taken
            .filter(|run| {
                run.agent()
                    .is_some_and(|other| other.subject() == by.subject())
            })
            .count())
    }

    fn login(
        &self,
        open: &Open,
        by: &Candidate,
        makes: bool,
        stage: Option<&Stage>,
        run: Option<&Run>,
    ) -> Result<(Vec<String>, LoginEvidence), W> {
        let (agent, provider) = by.subject();
        let profiles = self
            .routes
            .get(&(agent.into(), provider.into()))
            .ok_or(W::NoCandidate)?
            .as_ref()
            .map_err(|why| *why)?;
        let (mut ready, mut evidence, mut refused) =
            (Vec::new(), LoginEvidence::Retry, W::NoCandidate);
        let mut retry = Vec::new();
        let board = stage
            .filter(|_| run.is_none() && open.workspace().is_some_and(|by| !by.clouds.is_empty()))
            .map(|_| open.case.board());
        let prospect = (|| {
            let stage = stage?;
            let (digest, input) = board.as_ref()?.single_input(&stage.id)?;
            let attempt = open
                .case
                .runs
                .iter()
                .filter(|old| old.at(&stage.id, ""))
                .map(|old| old.attempt)
                .max()
                .unwrap_or(0)
                .saturating_add(1);
            Some(Run {
                item_uid: open.item.uid,
                pipeline_revision_id: open.case.revision_id,
                control_epoch: open.case.control_epoch,
                stage_id: stage.id.clone(),
                kind: Kind::Work,
                input_digest: digest.to_owned(),
                input: input.clone(),
                executor: Executor::Agent(by.clone()),
                attempt,
                ..Run::default()
            })
        })();
        let run = run.or(prospect.as_ref());
        let digest = run.map(|run| run.input_digest.as_str());
        for node in self.hosts(open) {
            let last = self.refused.get(&(node.clone(), provider.into()));
            if last == Some(&true) {
                refused = refused.min(W::ProviderLogin);
                continue;
            }
            if let Some(name) = node.strip_prefix("cloud:") {
                let Some((stage, digest)) = stage.zip(digest) else {
                    continue;
                };
                let Some(cloud) = open
                    .workspace()
                    .and_then(|workspace| workspace.clouds.get(name))
                else {
                    continue;
                };
                let errored = open.case.runs.iter().any(|past| {
                    past.stage_id == stage.id
                        && past.input_digest == digest
                        && (past.ended(Outcome::Errored) && past.node_id.as_ref() == Some(&node)
                            || past.evidence["cloud_avoid"]
                                .as_array()
                                .is_some_and(|nodes| {
                                    nodes.iter().any(|by| by.as_str() == Some(node.as_str()))
                                }))
                });
                let avoided = run.is_some_and(|run| {
                    run.evidence["cloud_avoid"].as_array().is_some_and(|nodes| {
                        nodes.iter().any(|by| by.as_str() == Some(node.as_str()))
                    })
                });
                if !errored
                    && !avoided
                    && work::cloud_request(open, stage, by, cloud, run).is_some()
                {
                    ready.push(node);
                    evidence = LoginEvidence::Verified;
                }
                continue;
            }
            match self.login_on(&node, provider, profiles.as_deref(), makes) {
                Ok(false) if last.is_some() => retry.push(node),
                Ok(verified) => {
                    if last.is_none() {
                        evidence = if verified {
                            LoginEvidence::Verified
                        } else {
                            evidence.max(LoginEvidence::Unrefused)
                        };
                    }
                    ready.push(node);
                }
                Err(why) => refused = refused.min(why),
            }
        }
        if ready.iter().any(|node| node.starts_with("cloud:")) {
            ready.retain(|node| self.available(node));
        }
        if !ready.iter().any(|node| self.available(node)) {
            ready.append(&mut retry);
        }
        if ready.is_empty() {
            Err(refused)
        } else {
            Ok((ready, evidence))
        }
    }

    fn login_on(
        &self,
        node: &str,
        provider: &str,
        profiles: Option<&[String]>,
        makes: bool,
    ) -> Result<bool, W> {
        let node = if node == agent::THREADS {
            &self.leader
        } else {
            node
        };
        if provider == "claude"
            && node == self.leader
            && let Some(ready) = self.project_accounts.get(&makes)
        {
            (*ready)?;
        } else if let Some(evidence) = self.credentials.get(&(node.into(), provider.into())) {
            let found = evidence.as_ref().map_err(|why| *why)?;
            if profiles.map_or(!found.contains("default"), |ids| {
                ids.iter().all(|id| !found.contains(id))
            }) {
                return Err(W::ProviderLogin);
            }
        } else {
            return Ok(false);
        }
        Ok(true)
    }
}

impl Engine {
    async fn deliver(&self, config: &Config) -> Result<()> {
        if let Some(bots) = &self.bots {
            bots.drop_ended_runs(&self.pool).await;
        }
        if self.node == agent::THREADS {
            return Ok(());
        }
        let ids = sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM stage_runs WHERE node_id = $1 AND state IN ('reserved', 'consumed', 'started')
             AND executor->>'type' = 'agent'
             AND (evidence->>'turn_id' IS NULL OR evidence->'cancel' = 'true' OR evidence ? 'lane_role'
                  OR (evidence->>'project_profile' IS NOT NULL AND check_after IS NULL))
             ORDER BY reserved_at",
        )
        .bind(&self.node)
        .fetch_all(&self.pool)
        .await?;
        if ids.is_empty() || crate::db::global_stop::current(&self.pool).await?.is_some() {
            return Ok(());
        }
        let (_, online, nodes) = self.nodes(config).await?;
        if !online.contains(&self.node) {
            return Ok(());
        }
        let mine = nodes.iter().find(|node| node["instance_id"] == self.node);
        let strained = mine.is_some_and(strained);
        refresh_provider_pressure_from_db(&self.pool).await;
        let danger = policy::effective_danger_pct_pg(&self.pool).await;
        for id in ids {
            let deliver = async {
                let open = runs::look(&self.pool, &config.workspaces, id).await?;
                let Some(run) = open.case.runs.iter().find(|r| {
                    r.id == id
                        && matches!(r.state, State::Reserved | State::Consumed | State::Started)
                }) else {
                    return Ok(());
                };
                if run.cloud().is_some()
                    || run.node_id.as_ref() != Some(&self.node)
                    || !worker_handles(run)
                {
                    return Ok(());
                }
                if let Some(by) = run.agent() {
                    let room = (&mut 1, danger, strained);
                    Box::pin(self.tend_thread(config, &open, run, by, room)).await?;
                }
                Ok::<_, Error>(())
            };
            let exclusive = async {
                use crate::db::postgres::PooledAdvisoryLock;
                let lock =
                    PooledAdvisoryLock::acquire(&self.pool, "project-thread", &id.to_string())
                        .await?;
                let result = deliver.await;
                lock.unlock().await?;
                result
            };
            let result = tokio::time::timeout(TEND_LIMIT, exclusive).await;
            if let Err(error) = result.map_err(Error::from).flatten() {
                tracing::warn!(run = %id, %error, "project thread not delivered");
            }
        }
        Ok(())
    }

    pub async fn tick(&self, config: &Config) -> Result<Option<DateTime<Utc>>> {
        let mut refusals = CloseRefusals::new();
        Box::pin(self.plan_tick(config, &mut refusals)).await
    }

    async fn archive_lanes(&self) -> Result<()> {
        let Some(bots) = self.bots.as_deref() else {
            return Ok(());
        };
        let rows = sqlx::query_as::<_, (Uuid,String,String,String)>(
            "SELECT id,executor->>'provider',evidence->>'parent',evidence->>'thread_id'
             FROM stage_runs r WHERE state='settled' AND evidence ? 'lane_role'
             AND NOT EXISTS (SELECT FROM sessions s WHERE s.channel_id=r.evidence->>'thread_id' AND s.status='turn_active')
             AND NOT EXISTS (SELECT FROM project_events e WHERE e.run_id=r.id AND e.kind='lane_archived')
             ORDER BY settled_at LIMIT 20"
        ).fetch_all(&self.pool).await?;
        for (run, provider, parent, thread) in rows {
            let (parent, thread) = (parent.parse()?, thread.parse()?);
            let Ok(target) = bots.input_target(&provider, parent, true).await else {
                continue;
            };
            if (target.set_archived)(thread, true).await.is_ok() {
                let archived =
                    "INSERT INTO project_events(project_id,item_uid,run_id,kind,actor,payload)
                    SELECT i.project_id,i.uid,r.id,'lane_archived',$2,'{}'
                    FROM stage_runs r JOIN project_items i ON i.uid=r.item_uid WHERE r.id=$1";
                sqlx::query(archived)
                    .bind(run)
                    .bind(ACTOR)
                    .execute(&self.pool)
                    .await?;
            }
        }
        Ok(())
    }

    async fn plan_tick(
        &self,
        config: &Config,
        refusals: &mut CloseRefusals,
    ) -> Result<Option<DateTime<Utc>>> {
        if crate::db::global_stop::current(&self.pool).await?.is_some() {
            return Ok(None);
        }
        runs::name_models(&self.pool).await?;
        let opened = runs::live(&self.pool, &config.workspaces).await?;
        let (offline, online, nodes) = self.nodes(config).await?;
        decision::close_ended(&self.pool).await?;
        if let Err(error) = self.archive_lanes().await {
            tracing::warn!(%error, "lane archive pending");
        }
        let mut room = self.room(config, &opened, online, nodes).await?;
        let mut next = None;
        for reviews in [false, true] {
            if reviews {
                next = Box::pin(self.plan(config, &opened, &mut room)).await;
            }
            room.slots = room.spare(config, reviews);
            for open in &opened {
                for run in open.case.runs.iter().filter(|run| run.open()) {
                    let deferred =
                        run.evidence["hold_review"].is_object() && !decision::owner_review(run);
                    if deferred != reviews {
                        continue;
                    }
                    let tended = Box::pin(self.tend(config, open, run, &offline, &mut room));
                    let tended = tokio::time::timeout(TEND_LIMIT, tended).await;
                    if let Err(error) = tended.map_err(Error::from).flatten() {
                        tracing::warn!(run = %run.id, %error, "project run not advanced");
                        if run.agent().is_some()
                            && run.cloud().is_none()
                            && agent::overdue(open, run)
                            && let Err(error) = self
                                .stalled(config, run, "재호출 조건을 확인하지 못했어요")
                                .await
                        {
                            tracing::warn!(run = %run.id, %error, "project delay not saved");
                        }
                    }
                }
            }
        }
        evals::conclude(&self.pool, &opened).await?;
        if let Err(error) = self.record_progress().await {
            tracing::warn!(%error, "session progress not recorded");
        }
        let projects = crate::db::projects::list(&self.pool).await?;
        for project in &projects {
            if project.live()
                && let Err(error) =
                    Box::pin(self.goals(config, project, |provider| room.admit_review(provider, 1)))
                        .await
            {
                tracing::warn!(project=%project.id,%error,"goal review deferred");
            }
            if project.live() {
                let admit = |name: &str| room.admit_review(name, 0);
                let told = Box::pin(self.tell_items(config, project, admit));
                let told = tokio::time::timeout(TEND_LIMIT, told).await;
                if let Err(error) = told.map_err(Error::from).flatten() {
                    tracing::warn!(project = %project.id, %error, "project items not told");
                }
            }
            if let Err(error) = self.finish(&project.id).await {
                tracing::warn!(project = %project.id, %error, "finished project not told");
            }
            let admit = |name: &str| room.admit_review(name, 1);
            if project.live()
                && self.bots.is_some()
                && let Err(error) = Box::pin(self.rules(config, project, admit)).await
            {
                tracing::warn!(project=%project.id,%error,"rule review deferred");
            }
        }
        Box::pin(self.close_sessions(&opened, &projects, refusals)).await?;
        Ok(next)
    }

    async fn finish(&self, id: &str) -> Result<()> {
        let finished = || sqlx::query_scalar::<_, i64>(FINISHED).bind(id);
        if finished().fetch_optional(&self.pool).await?.is_none() {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        let project = crate::db::projects::lock(&mut tx, id).await?;
        let Some(seq) = finished().fetch_optional(&mut *tx).await? else {
            return Ok(());
        };
        if !project.goals.is_empty()
            && (!project.live()
                || project
                    .goal_states(&mut tx)
                    .await?
                    .iter()
                    .any(|row| row["phase"] != "met" || row["done"] != seq))
        {
            return Ok(());
        }
        record(&mut tx, project.at(), "project_done", ACTOR, json!({})).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn nodes(
        &self,
        config: &Config,
    ) -> Result<(BTreeSet<String>, BTreeSet<String>, Vec<Value>)> {
        let ttl = config.cluster.lease_ttl_secs;
        let nodes = list_worker_nodes(&self.pool, ttl).await;
        let nodes = nodes.map_err(Error::msg)?;
        let nodes: Vec<_> = nodes
            .into_iter()
            .filter(|node| {
                node["instance_id"]
                    .as_str()
                    .is_some_and(|id| !id.starts_with("cloud:"))
            })
            .collect();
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
            (!self.node.starts_with("cloud:"))
                .then(|| self.node.clone())
                .into_iter()
                .collect()
        };
        Ok((of("offline"), online, nodes))
    }

    async fn room(
        &self,
        config: &Config,
        opened: &[Open],
        online: BTreeSet<String>,
        nodes: Vec<Value>,
    ) -> Result<Room> {
        let rule = &config.projects.judge_eval;
        let mut room = Room {
            leader: self.node.clone(),
            strained: nodes
                .iter()
                .filter(|node| strained(node))
                .filter_map(|node| node["instance_id"].as_str())
                .filter(|node| online.contains(*node))
                .map(str::to_owned)
                .collect(),
            online,
            danger: policy::effective_danger_pct_pg(&self.pool).await,
            paused: config.projects.paused_providers.clone(),
            trusted: evals::trusted(
                &self.pool,
                rule.min_samples,
                rule.min_agreement,
                rule.max_false_pass,
            )
            .await?,
            ..Room::default()
        };
        for open in opened {
            if open.project.live() || open.item.eval.is_some() {
                for by in open.case.definition.candidates() {
                    let (agent, provider) = by.subject();
                    let key = (agent.to_owned(), provider.to_owned());
                    if let std::collections::btree_map::Entry::Vacant(route) =
                        room.routes.entry(key)
                    {
                        let result = agent::parent_of(&self.pool, agent, Some(provider)).await;
                        let ready = result
                            .map(|(_, parent)| {
                                std::num::NonZeroU64::new(parent)
                                    .and_then(self.agent_ports.channel_profiles)
                                    .filter(|(kind, _)| kind.as_str() == provider)
                                    .map(|(_, ids)| ids)
                            })
                            .map_err(|err| match err.downcast_ref::<ProviderRouteError>() {
                                Some(ProviderRouteError::Database(_)) => W::RetryAfter,
                                _ => W::NoCandidate,
                            });
                        route.insert(ready);
                    }
                }
            }
        }
        for mut node in nodes
            .into_iter()
            .filter(|n| !room.routes.is_empty() && n["status"] == "online")
        {
            crate::services::cluster::readiness::attach_diagnostics(&mut node, |_, _| None);
            let Some(providers) = node["provider_readiness"]["providers"].as_object() else {
                continue;
            };
            let Some(id) = node["instance_id"].as_str() else {
                continue;
            };
            for (provider, check) in providers {
                let evidence = &node["capabilities"]["execution_readiness"]["providers"][provider];
                let ready = if check["cli_usable"] == false || evidence["failure"].is_string() {
                    Err(W::RetryAfter)
                } else if check["credential_present"].is_boolean()
                    && let Some(profiles) = evidence["credential_profiles"].as_object()
                {
                    Ok(profiles
                        .iter()
                        .filter(|(_, found)| **found == true)
                        .map(|(id, _)| id.clone())
                        .collect())
                } else {
                    continue;
                };
                room.credentials
                    .insert((id.into(), provider.clone()), ready);
            }
        }
        let refused: Vec<(String, String, bool)> = sqlx::query_as(
            "SELECT r.node_id, r.executor->>'provider', bool_or(r.check_after > now())
             FROM stage_runs r WHERE r.node_id <> 'threads' AND r.outcome = 'not_started'
               AND r.verdict->'report'->>'provider_wait' = 'provider_login'
               AND NOT EXISTS (SELECT 1 FROM stage_runs ok WHERE ok.node_id = r.node_id
                     AND ok.executor->>'provider' = r.executor->>'provider'
                     AND ok.outcome IN ('passed', 'rejected') AND ok.settled_at > r.settled_at)
               AND NOT EXISTS (SELECT 1 FROM sessions s JOIN turns t USING (session_key)
                     WHERE s.instance_id = r.node_id AND t.provider = r.executor->>'provider'
                       AND t.terminal_outcome = 'completed' AND t.finished_at > r.settled_at) GROUP BY 1, 2",
        )
        .fetch_all(&self.pool)
        .await?;
        room.refused = (refused.into_iter().map(|(node, by, now)| ((node, by), now))).collect();
        if room.routes.keys().any(|(_, provider)| provider == "claude")
            && project_accounts_enabled()
        {
            for makes in [false, true] {
                let ready = project_account("claude", None, makes, room.danger)
                    .await
                    .map(|_| ())
                    .map_err(|(_, reason)| reason);
                room.project_accounts.insert(makes, ready);
            }
        }
        for open in opened {
            let active = open.case.runs.iter().filter(|run| run.open());
            room.add(config, open, active.cloned());
        }
        if let Err(error) = self.login_notices(config, &room, opened).await {
            tracing::warn!(%error, "project login recovery not saved");
        }
        room.cap(opened);
        Ok(room)
    }

    async fn login_notices(
        &self,
        config: &Config,
        room: &Room,
        opened: &[Open],
    ) -> sqlx::Result<()> {
        let mut logins = BTreeMap::new();
        for open in opened
            .iter()
            .filter(|o| o.project.live() || o.item.eval.is_some())
        {
            let initial = || (open, LoginHistory::default());
            let title = open.item.title.as_str();
            for run in &open.case.runs {
                let Some(by) = run.agent() else { continue };
                let failed = run.provider_wait() == Some(W::ProviderLogin);
                let at = match (failed, run.started_at) {
                    (true, _) => run.settled_at.unwrap_or(run.reserved_at),
                    (false, Some(started)) => started,
                    _ => continue,
                };
                let host = run.node_id.as_deref().filter(|n| *n != agent::THREADS);
                let key = (&open.project.id, &by.provider);
                let (_, history) = logins.entry(key).or_insert_with(initial);
                let evidence = host
                    .and_then(|_| room.login(open, by, false, None, None).ok())
                    .map(|(_, evidence)| evidence)
                    .unwrap_or_default();
                history.verified |= evidence == LoginEvidence::Verified;
                if history.latest.is_none_or(|(seen, _)| at > seen) {
                    let notify = failed && evidence == LoginEvidence::Retry;
                    history.latest = Some((at, notify.then_some((by, title))));
                }
            }
            let pipeline = &open.case.definition;
            let stages = &pipeline.stages;
            let shared = pipeline.roles.iter().map(|(role, listed)| {
                let makes = stages.iter().any(|stage| {
                    stage.role() == Some(role.as_str())
                        && stage.candidates().is_none()
                        && stage.judges().is_none()
                });
                (makes, listed.as_slice())
            });
            let own = stages
                .iter()
                .filter_map(|stage| Some((stage.judges().is_none(), stage.candidates()?)));
            for (makes, candidates) in shared.chain(own) {
                for by in candidates {
                    let key = (&open.project.id, &by.provider);
                    let (missing, verified) = match room.login(open, by, makes, None, None) {
                        Err(W::ProviderLogin) => (Some((by, title)), false),
                        Ok((_, LoginEvidence::Unrefused)) => (None, false),
                        Ok((_, LoginEvidence::Verified)) | Err(W::ProviderLimited) => (None, true),
                        _ => continue,
                    };
                    let (_, history) = logins.entry(key).or_insert_with(initial);
                    history.verified |= verified;
                    history.missing = history.missing.or(missing);
                }
            }
        }
        let mut recovered = Vec::new();
        for ((id, provider), (open, history)) in logins {
            let key = format!("project:{id}:login:{provider}");
            let failure = history.latest.and_then(|(_, failed)| failed);
            if let Some(subject) = history.missing.or(failure.filter(|_| !history.verified)) {
                if let Err(error) = self.tell_login(config, &open.project, subject, &key).await {
                    tracing::warn!(%error, "project login notice failed");
                }
            } else {
                recovered.push(LoginRecovery {
                    key,
                    project: id,
                    provider,
                    verified: history.verified,
                    hosts: open
                        .workspace()
                        .into_iter()
                        .flat_map(|w| room.eligible(w))
                        .map(String::as_str)
                        .collect(),
                });
            }
        }
        crate::db::message_outbox::release_dedupe_keys(&self.pool, recovered).await
    }

    async fn tell_login(
        &self,
        config: &Config,
        project: &Project,
        (by, item): LoginSubject<'_>,
        key: &str,
    ) -> Result<()> {
        let (worker, provider) = by.subject();
        let (bot, channel) = if project.owner_channel_id.is_some() {
            let owner = decision::asker(config, project);
            let route = agent::owner_route(&self.pool, owner, Some(project), None).await?;
            let channel = route.target();
            (route.0, channel)
        } else {
            agent::parent_of(&self.pool, worker, Some(provider)).await?
        };
        let guide = W::ProviderLogin.label().split_once('\n');
        let (title, page) = (
            format!("{provider} 계정 · {}", work::shown_title(item)),
            page(config, &project.id, None),
        );
        let card = CardNotice {
            reason: guide.map(|(_, guide)| guide.into()),
            ..CardNotice::new("project_login", title, Some(&project.name), page)
        };
        let mut conn = self.pool.acquire().await?;
        send_once(&mut conn, (&*bot, channel), ("project_login", key), &card).await?;
        Ok(())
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
            let admit = |provider: &str| room.admit_review(provider, usize::from(!reviewing(run)));
            return Box::pin(self.tend_decision(config, open, run, admit)).await;
        }
        let stopping = open.project.control == Control::Stopping;
        let hurried = stopping && open.project.stop_mode == Some(StopMode::Immediate);
        let stopped = hurried || open.item.over();
        if stopped && run.evidence["cancel"].is_null() {
            return cancel(&self.pool, config, run).await;
        }
        if run.cloud().is_some() {
            return Box::pin(self.tend_cloud(config, open, run, room)).await;
        }
        let worker = run
            .node_id
            .as_deref()
            .filter(|node| *node != agent::THREADS && run.agent().is_some());
        let cancelling = run.evidence["cancel"] == true;
        let homes = if run.state == State::Reserved && run.agent().is_some() {
            room.homes(open, run)
        } else {
            Ok(room.physical_hosts(open))
        };
        let ready = |nodes: &[String]| nodes.iter().any(|node| room.available(node));
        if run.state == State::Reserved
            && let Some(node) = worker
            && (!room.online.contains(node) || !cancelling && room.strained.contains(node))
            && let Ok(homes) = homes.as_deref()
            && ready(homes)
        {
            let next = room.slots.roomiest(homes).cloned();
            let dir = next.as_deref().map(|node| agent::worktree_dir(open, node));
            let mut moved = false;
            super::mark(&self.pool, config, run, |r, now| {
                if r.state == State::Reserved && r.node_id == run.node_id {
                    r.node_id.clone_from(&next);
                    if r.cloud().is_some() {
                        r.evidence["cloud_assigned_at"] = json!(now);
                    }
                    if let Some(fields) = r.evidence.as_object_mut() {
                        for field in [
                            "error",
                            "error_at",
                            "recheck_block",
                            "node_offline",
                            "waiting_node",
                            "worktree_dir",
                            "worktree_dir_missing",
                        ] {
                            fields.remove(field);
                        }
                        if let Some(dir) = &dir {
                            fields.insert("worktree_dir".into(), json!(dir));
                        }
                    }
                    moved = true;
                }
            })
            .await?;
            if moved {
                room.settle(run.id, next);
            }
            return Ok(());
        }
        let wanted = if run.state == State::Reserved && run.node_id.is_none() {
            let nodes = open.workspace().map_or(&[][..], |ws| &ws.nodes);
            let nodes = Some(nodes).filter(|nodes| !ready(nodes));
            nodes.and_then(|nodes| nodes.first().map(String::as_str))
        } else {
            worker
        };
        let waiting = wanted
            .filter(|node| *node != agent::THREADS && !room.online.contains(*node))
            .or_else(|| {
                run.node_id
                    .as_deref()
                    .filter(|node| offline.contains(*node))
            });
        let lost = waiting.is_some();
        if lost != (run.evidence["node_offline"] == true)
            || waiting != run.evidence["waiting_node"].as_str()
        {
            super::mark(&self.pool, config, run, |r, _| {
                if r.node_id == run.node_id && r.state == run.state {
                    r.evidence["node_offline"] = json!(lost);
                    r.evidence["waiting_node"] = json!(waiting);
                }
            })
            .await?;
        }
        if worker.is_some() && lost {
            let thread = agent::thread_of(run).unwrap_or_default();
            if cancelling
                && let Some(by) = run.agent()
                && thread_unoccupied(&self.pool, thread, &by.provider, by.agent.as_deref()).await?
            {
                return end(&self.pool, config, run, Outcome::Cancelled, "중단했습니다.").await;
            }
            if agent::overdue(open, run) {
                return self
                    .stalled(config, run, "실행 노드가 오프라인이에요")
                    .await;
            }
            return Ok(());
        }
        let homes = match homes {
            Err(why) if worker.is_none() && !cancelling => {
                let withdraw = |latest: &mut Open| {
                    latest.case.withdraw(run, latest.case.now, why);
                    Ok(())
                };
                let ws = &config.workspaces;
                runs::change(&self.pool, ws, run.item_uid, false, ACTOR, withdraw).await?;
                return Ok(());
            }
            homes => homes.unwrap_or_default(),
        };
        let full =
            room.slots.roomiest(&homes).is_none() && worker.is_none() && run.agent().is_some()
                || room.capped.contains(&run.id);
        let held = Held {
            full,
            resting: room.resting.contains(&run.id),
            strained: !cancelling && room.held_by_load(run, &homes),
        };
        if self.watch(config, open, run, offline, &held).await? || held.strained {
            return Ok(());
        }
        let Some(by) = run.agent() else { return Ok(()) };
        if let Some(node) = worker
            && run.state == State::Reserved
            && run.evidence["worktree_dir_missing"].is_string()
        {
            let dir = json!(agent::worktree_dir(open, node));
            if run.evidence["worktree_dir"] != dir {
                super::mark(&self.pool, config, run, |r, _| {
                    if r.state == State::Reserved && r.node_id == run.node_id {
                        r.evidence["worktree_dir"] = dir;
                    }
                })
                .await?;
            }
        }
        if worker.is_some() && (run.started_at.is_none() || worker_handles(run)) {
            return Ok(());
        }
        if run.state == State::Reserved && !cancelling {
            let Some(workspace) = open.workspace() else {
                return Ok(());
            };
            let node = room.slots.roomiest(&homes);
            let cloud = node.is_some_and(|node| node.starts_with("cloud:"));
            if cloud || !workspace.nodes.is_empty() {
                if let Some(node) = node.filter(|node| !full && room.available(node)) {
                    let dir = agent::worktree_dir(open, node);
                    let mut placed = false;
                    super::mark(&self.pool, config, run, |r, now| {
                        if r.state == State::Reserved && r.node_id.is_none() {
                            r.node_id = Some(node.clone());
                            r.evidence["worktree_dir"] = json!(dir);
                            if r.cloud().is_some() {
                                r.evidence["cloud_assigned_at"] = json!(now);
                                if let Some(fields) = r.evidence.as_object_mut() {
                                    fields.remove("node_offline");
                                    fields.remove("waiting_node");
                                }
                            }
                            placed = true;
                        }
                    })
                    .await?;
                    if placed {
                        room.settle(run.id, Some(node.clone()));
                    }
                }
                return Ok(());
            }
            if !workspace.clouds.is_empty() && !homes.contains(&room.leader) {
                return Ok(());
            }
        }
        let danger = room.danger;
        let node = worker.unwrap_or(&room.leader);
        let strained = room.strained.contains(node);
        let slots = room.slots.on(node);
        Box::pin(self.tend_thread(config, open, run, by, (slots, danger, strained))).await
    }

    async fn tend_cloud(
        &self,
        config: &Config,
        open: &Open,
        run: &Run,
        room: &mut Room,
    ) -> Result<()> {
        if run.state != State::Reserved || run.evidence["cancel"] == true {
            return self.watch_cloud(config, open, run).await;
        }
        let Some(node) = run.node_id.as_ref() else {
            return Ok(());
        };
        let allowed = room
            .homes(open, run)
            .is_ok_and(|homes| homes.contains(node));
        let assigned_at = run.evidence["cloud_assigned_at"]
            .as_str()
            .and_then(|at| at.parse::<DateTime<Utc>>().ok())
            .unwrap_or(run.reserved_at);
        let idle = open.case.now >= assigned_at + chrono::Duration::minutes(super::IDLE_MINUTES);
        if !allowed || idle {
            let mut moved = false;
            super::mark(&self.pool, config, run, |current, _| {
                if current.state != State::Reserved || current.node_id != run.node_id {
                    return;
                }
                moved = current.release_cloud_before_start(if idle {
                    "클라우드 실행을 시작할 컴퓨터가 없어 다시 배정합니다."
                } else {
                    "클라우드 실행 조건이 바뀌어 다시 배정합니다."
                });
            })
            .await?;
            if moved {
                room.settle(run.id, None);
            }
            return Ok(());
        }
        Ok(())
    }

    async fn plan(
        &self,
        config: &Config,
        opened: &[Open],
        room: &mut Room,
    ) -> Option<DateTime<Utc>> {
        room.next_wake = None;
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
        let mut pending = Vec::new();
        for open in order {
            self.collect_picks(config, open, true, room, &mut pending)
                .await;
        }
        let urgent = |open: &Open| open.item.priority == Some(Priority::Now);
        for queue in queues.values_mut() {
            queue.sort_by_key(|open| {
                (
                    open.item.status == ItemStatus::Waiting || open.item.hold_condition.is_some(),
                    !urgent(open),
                    open.item.pipeline_revision_id.is_none(),
                )
            });
            queue.reverse();
        }
        loop {
            let running = |id: &str| {
                let mine = opened.iter().filter(|open| open.project.id == id);
                let uids: BTreeSet<_> = mine.map(|open| open.item.uid).collect();
                let runs = room.open.iter().filter(|run| uids.contains(&run.item_uid));
                runs.filter(|run| run.underway() && !room.parked(run))
                    .count()
            };
            let heads = queues.iter().filter_map(|(id, queue)| {
                let open = queue.last()?;
                let full = seats
                    .get(id)
                    .is_some_and(|used| *used >= open.project.max_active_items);
                Some(((full, !urgent(open), running(id), *id), *open))
            });
            let Some(((full, .., id), open)) = heads.min_by_key(|(rank, _)| *rank) else {
                break;
            };
            queues.get_mut(id)?.pop();
            if self
                .collect_picks(config, open, !full, room, &mut pending)
                .await
            {
                *seats.entry(id).or_default() += 1;
            }
        }
        if !pending.is_empty()
            && !matches!(crate::db::global_stop::current(&self.pool).await, Ok(None))
        {
            return room.next_wake;
        }
        let commands = &config.projects.pick_order_command;
        let answers =
            futures::future::join_all(pending.into_iter().map(|(open, requests)| async move {
                let results =
                    futures::future::join_all(requests.into_iter().map(|request| async move {
                        let answer = pick_provider(commands, &open.item.id, &request).await;
                        (request, answer)
                    }))
                    .await;
                (open, results.into_iter().collect::<Picks>())
            }))
            .await;
        if !answers.is_empty()
            && !matches!(crate::db::global_stop::current(&self.pool).await, Ok(None))
        {
            return room.next_wake;
        }
        for (open, answers) in answers {
            room.picking.remove(&open.item.uid);
            let pick = |request| answers.get(&request).cloned().ok_or(W::Seat);
            let _ = self
                .plan_one(config, open, None, true, room, Some(&pick))
                .await;
        }
        for open in opened {
            if let Some(eval) = evals::unasked(open) {
                let _ = self
                    .plan_one(config, open, Some(eval), true, room, None)
                    .await;
            }
        }
        room.next_wake
    }

    async fn collect_picks<'a>(
        &self,
        config: &Config,
        open: &'a Open,
        seat: bool,
        room: &mut Room,
        pending: &mut Vec<(&'a Open, BTreeSet<PickRequest>)>,
    ) -> bool {
        if config.projects.pick_order_command.is_empty() || !seat {
            return self
                .plan_one(config, open, None, seat, room, None)
                .await
                .unwrap_or(false);
        }
        let requests = Mutex::new(BTreeSet::new());
        let spare = room.spare(config, true);
        let mut hosts = room.physical_hosts(open);
        if open.workspace().is_some_and(|by| !by.clouds.is_empty()) {
            for stage in &open.case.definition.stages {
                let Some(role) = stage.role() else { continue };
                let Some(candidates) = open.case.definition.roles.get(role) else {
                    continue;
                };
                let makes = stage.judges().is_none();
                for candidate in candidates {
                    if let Ok((ready, _)) = room.login(open, candidate, makes, Some(stage), None) {
                        for node in ready.into_iter().filter(|node| node.starts_with("cloud:")) {
                            if !hosts.contains(&node) {
                                hosts.push(node);
                            }
                        }
                    }
                }
            }
        }
        let remaining = hosts.iter().map(|node| spare.startable(node)).sum();
        let pick = |request| {
            let mut asks = requests.lock().map_err(|_| W::Seat)?;
            if asks.len() < remaining {
                asks.insert(request);
            }
            Err(W::Seat)
        };
        let Some(active) = self
            .plan_one(config, open, None, seat, room, Some(&pick))
            .await
        else {
            return false;
        };
        let requests = requests.into_inner().unwrap_or_default();
        if requests.is_empty() {
            active
        } else {
            let mut homes = room.physical_hosts(open);
            if open.workspace().is_some_and(|by| !by.clouds.is_empty()) {
                for request in &requests {
                    let Some(stage) = open.case.definition.stage(&request.stage) else {
                        continue;
                    };
                    let Some(role) = stage.role() else { continue };
                    let Some(candidates) = open.case.definition.roles.get(role) else {
                        continue;
                    };
                    let makes = stage.judges().is_none();
                    for candidate in candidates {
                        if let Ok((ready, _)) =
                            room.login(open, candidate, makes, Some(stage), None)
                        {
                            for node in ready.into_iter().filter(|node| node.starts_with("cloud:"))
                            {
                                if !homes.contains(&node) {
                                    homes.push(node);
                                }
                            }
                        }
                    }
                }
            }
            room.picking.insert(open.item.uid, requests.len());
            room.homes.insert(open.item.uid, homes);
            pending.push((open, requests));
            true
        }
    }

    async fn plan_one(
        &self,
        config: &Config,
        open: &Open,
        only: Option<(&str, &str)>,
        seat: bool,
        room: &mut Room,
        pick: Option<&PickOrder<'_>>,
    ) -> Option<bool> {
        let load =
            |stage: &Stage, role: &str, by: &Candidate| room.load(config, open, stage, role, by);
        let seat = Seat {
            only,
            seat,
            load: &load,
            pick,
        };
        let planned = runs::plan(&self.pool, &config.workspaces, open.item.uid, seat, ACTOR).await;
        let (plan, reserved) = match planned {
            Ok(planned) => planned,
            Err(error) => {
                tracing::warn!(item = %open.item.id, %error, "project item not planned");
                return None;
            }
        };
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
        room.next_wake = plan
            .waiting
            .iter()
            .filter_map(|by| by.until)
            .chain(room.next_wake)
            .min();
        room.add(config, open, reserved);
        Some(
            room.open
                .iter()
                .any(|run| run.item_uid == open.item.uid && room.active(run)),
        )
    }

    async fn close_sessions(
        &self,
        opened: &[Open],
        projects: &[Project],
        refusals: &mut CloseRefusals,
    ) -> Result<()> {
        let mut current = CloseRefusals::new();
        for project in projects.iter().filter(|by| by.control == Control::Stopping) {
            let busy = |open: &Open| open.project.id == project.id;
            if opened.iter().any(busy) {
                continue;
            }
            let mut conn = self.pool.acquire().await?;
            let sessions = projects::sessions(&mut conn, &project.id).await?;
            drop(conn);
            for session in sessions {
                if let Err(error) = (self.agent_ports.close_session)(&session, PROJECT_STOP).await {
                    let key = (project.id.clone(), project.control_epoch, session);
                    if refusals.get(&key) != Some(&error) {
                        tracing::warn!(project = %project.id, %error, "project session not closed");
                    }
                    current.insert(key, error);
                }
            }
            runs::close_down(&self.pool, &project.id).await?;
        }
        *refusals = current;
        Ok(())
    }
}
