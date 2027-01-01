use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::types::Json;
use sqlx::{PgConnection, PgExecutor, PgPool};
use uuid::Uuid;

use super::error::{ProjectError, Result};
use super::events::{Place, record};
use super::items::{self, Item};
use super::phases::PhaseClock;
use super::repeats;
use super::split::{self, Child};
use super::waiting;
use super::{
    Control, Project, Workspaces, conflict, find, invalid, lock, missing, pipelines, sessions,
    share, write,
};
use crate::domain::decision_options::AskOption;
use crate::domain::pipeline::WorkspaceConfig;
use crate::domain::pipeline::{
    Candidate, Case, Definition, Desk, Executor, Failure, ItemStatus, Kind, NODE_STRAINED, Outcome,
    Plan, Run, SPLIT, Stage, StageView, State, Tool, WaitReason as W,
};
use crate::utils::github_links::pull_request;

use crate::domain::pipeline::Condition;

mod active_seats;
pub use active_seats::admits;
use active_seats::{Mate, limit_new_items};

const TOKEN: &str = "token";
pub const TOOL_HASH: &str = "tool_hash";
const REST_MINUTES: i32 = 60;

pub type Seats = BTreeMap<String, u32>;
pub type Load<'a> = dyn Fn(&Stage, &str, &Candidate) -> Result<usize, W> + Sync + 'a;

#[derive(Clone, Copy)]
pub struct Seat<'a> {
    pub only: Option<(&'a str, &'a str)>,
    pub seat: bool,
    pub load: &'a Load<'a>,
    pub pick: Option<&'a crate::domain::pipeline::PickOrder<'a>>,
}

pub const NO_SEAT: Seat<'static> = Seat {
    only: None,
    seat: false,
    load: &|_, _, _| Err(W::Seat),
    pick: None,
};

pub struct Open {
    pub project: Project,
    pub item: Item,
    pub case: Case,
    pub needs: Vec<String>,
    pub notes: Vec<(&'static str, Value)>,
    workspace: Option<WorkspaceConfig>,
    pub(super) blocked: bool,
    pub(super) children: Vec<Child>,
    before: Item,
    stored: Vec<Run>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectItem"))]
pub struct ItemView {
    #[serde(flatten)]
    pub item: Item,
    pub depends_on: Vec<String>,
    pub children: Vec<Child>,
    pub stages: Vec<StageView>,
    pub spent_usd: f64,
    pub paid_cap_usd: Option<f64>,
}

macro_rules! runs {
    ($rest:expr) => {
        sqlx::query_scalar(concat!(
            "SELECT to_jsonb(r) || jsonb_build_object('input_digest', encode(r.input_digest, 'hex'))
             FROM stage_runs r ",
            $rest
        ))
    };
}

macro_rules! due {
    () => {
        "(r.state = 'reserved' OR r.state <> 'settled' AND (r.check_after <= clock_timestamp()
             OR r.node_id LIKE 'cloud:%' AND r.executor->>'type' = 'agent' AND r.check_after IS NULL))
         AND (r.resource_held OR p.control = 'running' AND r.control_epoch = p.control_epoch
              OR p.control = 'stopping' AND r.node_id IS NOT NULL AND r.state <> 'reserved'
                 AND r.executor->>'type' = 'tool' AND r.started_at IS NOT NULL AND r.handle IS NOT NULL
              OR r.state <> 'reserved' AND r.node_id LIKE 'cloud:%' AND r.executor->>'type' = 'agent')"
    };
}

pub(super) async fn load(
    conn: &mut PgConnection,
    project: &Project,
    items: Vec<Item>,
    workspaces: &Workspaces,
) -> Result<Vec<Open>> {
    let uids: Vec<_> = items.iter().map(|item| item.uid).collect();
    let pins: Vec<_> = items
        .iter()
        .filter_map(|item| item.pipeline_revision_id)
        .collect();
    let revisions: Vec<(Uuid, String, i64, Value, String)> = sqlx::query_as(
        "SELECT r.id, r.project_id, r.revision, r.definition, p.workspace_id
         FROM project_pipeline_revisions r JOIN projects p ON p.id = r.project_id
         WHERE r.id = ANY($1) OR (r.project_id = $2 AND r.revision = $3)",
    )
    .bind(pins)
    .bind(&project.id)
    .bind(project.pipeline_revision)
    .fetch_all(&mut *conn)
    .await?;
    let mut current = Uuid::nil();
    let mut known: HashMap<Uuid, (Definition, Option<&WorkspaceConfig>)> = HashMap::new();
    for (id, owner, revision, definition, workspace) in revisions {
        if (&owner, revision) == (&project.id, project.pipeline_revision) {
            current = id;
        }
        let definition = pipelines::parse(&definition)?;
        known.insert(id, (definition, workspaces.get(&workspace)));
    }
    let needs: Vec<(Uuid, String, bool)> = sqlx::query_as(
        "SELECT e.item_uid, d.id, d.released_at IS NULL
         FROM project_item_deps e JOIN project_items d ON d.uid = e.depends_on_uid
         WHERE e.item_uid = ANY($1) ORDER BY d.id",
    )
    .bind(&uids)
    .fetch_all(&mut *conn)
    .await?;
    let runs: Vec<Json<Run>> = runs!("WHERE item_uid = ANY($1) ORDER BY reserved_at, attempt")
        .bind(&uids)
        .fetch_all(&mut *conn)
        .await?;
    let mut runs_of: HashMap<Uuid, Vec<Run>> = HashMap::new();
    for Json(run) in runs {
        runs_of.entry(run.item_uid).or_default().push(run);
    }
    let listed = runs_of.values().flatten().map(|run| &run.evidence[SPLIT]);
    let listed = listed.filter_map(Value::as_array).flatten();
    let listed = listed.filter_map(Value::as_str).collect();
    let children = split::children(conn, &project.id, &listed).await?;
    let now = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(conn)
        .await?;
    let opened = items.into_iter().map(|item| {
        let revision_id = item.pipeline_revision_id.unwrap_or(current);
        let (definition, workspace) = known
            .get(&revision_id)
            .ok_or_else(|| missing("revision", revision_id))?;
        let mut definition = definition.clone();
        let runs = runs_of.remove(&item.uid).unwrap_or_default();
        let pinned = || brief_trial(&runs, revision_id);
        if let Some(eval) = item.eval.as_ref().or_else(pinned)
            && let Some(text) = eval["brief"].as_str()
            && let Some(stage) = definition.stages.iter_mut().find(|s| eval["stage"] == s.id)
            && let crate::domain::pipeline::Work::Agent { brief, .. } = &mut stage.run
        {
            text.clone_into(brief);
        }
        let owner = item.uid;
        let mine = needs.iter().filter(move |(uid, ..)| *uid == owner);
        let merged = item.pr_from_stage && item.pr_state.as_deref() == Some("merged");
        let merged = runs.iter().filter(|run| {
            let made = landed(run, item.repo.as_deref()).map(|(url, _)| url);
            merged && made.is_some() && made == item.pr_url
        });
        let merged = merged.map(|run| run.id).collect();
        let mut open = Open {
            case: Case {
                definition,
                tools: workspace
                    .map(WorkspaceConfig::regular_tools)
                    .unwrap_or_default(),
                item_uid: item.uid,
                revision_id,
                control_epoch: project.control_epoch,
                level: item.level.clone(),
                spec: item
                    .pinned_spec
                    .clone()
                    .unwrap_or_else(|| item.spec.clone()),
                cap_usd: item.cap_usd,
                paid_cap_usd: project.paid_cap_usd,
                runs: runs.clone(),
                merged,
                now,
            },
            project: project.clone(),
            needs: mine.clone().map(|(_, id, _)| id.clone()).collect(),
            notes: Vec::new(),
            workspace: workspace.cloned(),
            blocked: false,
            children: Vec::new(),
            before: item.clone(),
            item,
            stored: runs,
        };
        let split = open.case.split().is_some();
        let own = open.case.children();
        let own = children.iter().filter(|child| own.contains(&*child.id));
        open.children = own.cloned().collect();
        let waits = |(_, id, unreleased): &(Uuid, String, bool)| match open.child(id) {
            Some(child) => split && child.status != ItemStatus::Done,
            None => *unreleased,
        };
        open.blocked = mine.into_iter().any(waits);
        Ok(open)
    });
    opened.collect()
}

fn brief_trial(runs: &[Run], revision: Uuid) -> Option<&Value> {
    runs.iter()
        .filter(|r| r.pipeline_revision_id == revision)
        .find_map(|r| r.evidence.get("brief_trial"))
}

pub async fn open(
    conn: &mut PgConnection,
    uid: Uuid,
    whole: bool,
    workspaces: &Workspaces,
) -> Result<Open> {
    let project = sqlx::query_scalar("SELECT project_id FROM project_items WHERE uid = $1");
    let project: Option<String> = project.bind(uid).fetch_optional(&mut *conn).await?;
    let project = project.ok_or_else(|| missing("item", uid))?;
    let project = match whole {
        true => lock(conn, &project).await?,
        false => share(conn, &project).await?,
    };
    let items = items::locked(conn, &project.id, &[uid]).await?;
    Ok(load(conn, &project, items, workspaces).await?.remove(0))
}

impl Open {
    pub fn workspace(&self) -> Option<&WorkspaceConfig> {
        self.workspace.as_ref()
    }

    pub fn view(mut self) -> ItemView {
        self.item.eval = None;
        ItemView {
            stages: self.case.stages(&self.case.board()),
            spent_usd: self.case.spent_usd(),
            paid_cap_usd: self.project.paid_cap_usd,
            depends_on: self.needs,
            children: self.children,
            item: self.item,
        }
    }

    pub(super) fn linked(&self) -> impl Iterator<Item = &Child> {
        let linked = |child: &&Child| self.needs.contains(&child.id);
        self.children.iter().filter(linked)
    }

    pub(super) fn child(&self, id: &str) -> Option<&Child> {
        self.children.iter().find(|child| child.id == id)
    }

    pub fn admits(&self, run: &Run) -> bool {
        self.project.control == Control::Running
            && self.project.control_epoch == run.control_epoch
            && !self.item.over()
    }

    pub(super) fn redo(&mut self, stage: &str, key: &str, reason: &str) -> Result<()> {
        let split = self.case.split().is_some_and(|run| run.stage_id == stage);
        self.case.redo(stage, key, reason)?;
        if split {
            self.item.released_at = None;
        }
        Ok(())
    }

    pub(super) fn startable(&self) -> bool {
        self.item.hold_condition.is_none() && self.startable_without_hold()
    }

    fn startable_without_hold(&self) -> bool {
        use ItemStatus::{Draft, Waiting};
        self.project.live() && !self.item.over() && !matches!(self.item.status, Draft | Waiting)
    }

    fn pin(&mut self) {
        self.item.pipeline_revision_id = Some(self.case.revision_id);
        self.item.pinned_spec = Some(self.case.spec.clone());
    }

    pub(super) async fn repinned(
        &self,
        conn: &mut PgConnection,
        workspaces: &Workspaces,
        reason: &str,
    ) -> Result<Self> {
        let mut item = self.item.clone();
        item.pipeline_revision_id = None;
        item.pinned_spec = None;
        let mut fresh = load(conn, &self.project, vec![item], workspaces)
            .await?
            .remove(0);
        fresh.before.clone_from(&self.item);
        fresh.pin();
        fresh.case.resplit();
        let mut pinned = json!({"revision": self.project.pipeline_revision, "reason": reason});
        let old = self.item.pinned_spec.as_ref().map(|spec| &spec.acceptance);
        if let Some(old) = old.filter(|old| **old != fresh.case.spec.acceptance) {
            pinned["acceptance"] = json!(old);
        }
        fresh.notes.push(("item_repinned", pinned));
        Ok(fresh)
    }

    async fn reserve(
        &mut self,
        conn: &mut PgConnection,
        workspaces: &Workspaces,
        seat: Seat<'_>,
    ) -> Result<Plan> {
        let split = self.case.split().is_some();
        let startable = self.startable() && !self.blocked && !split;
        let refresh = startable
            && self.item.eval.is_none()
            && self.item.status == ItemStatus::Running
            && !self.case.runs.iter().any(Run::open)
            && self.item.issue_changed()?;
        let mut fresh = if refresh {
            Some(self.repinned(conn, workspaces, "이슈 내용 변경").await?)
        } else {
            None
        };
        let open = fresh.as_mut().unwrap_or(self);
        let free = !startable || files_available(conn, open).await?;
        let repeat = match startable {
            true => repeats::unmet(conn, &open.item, &open.case).await?,
            false => None,
        };
        let plan = open.replan_with((free, repeat), seat, false);
        if let Some(fresh) = fresh {
            if plan.reserved.is_empty() {
                self.item.status_reason = fresh.item.status_reason;
            } else {
                *self = fresh;
            }
        }
        Ok(plan)
    }

    pub(super) fn replan(&mut self, seat: Seat<'_>) -> Plan {
        self.replan_with((true, None), seat, true)
    }

    fn replan_with(
        &mut self,
        (files_available, repeat): (bool, Option<W>),
        seat: Seat<'_>,
        partial: bool,
    ) -> Plan {
        if let Some(condition) = &self.item.hold_condition {
            let until = match condition {
                Condition::After {
                    at, pending: None, ..
                } => Some(*at),
                Condition::Decision { after, .. } => (*after).filter(|at| *at > self.case.now),
                _ => None,
            };
            return self.wait_on_item(W::HoldCondition, until, partial);
        }
        if self
            .case
            .runs
            .iter()
            .any(|r| r.open() && r.evidence["hold_review"].is_object())
        {
            return Plan::default();
        }
        if !self.startable() || self.item.eval.is_some() && seat.only.is_none() {
            return Plan::default();
        }
        if self.workspace.is_none() {
            return self.wait_on_item(W::WorkspaceMissing, None, false);
        }
        if let Some(W::RepeatReason) = repeat {
            return self.wait_on_item(W::RepeatReason, None, partial);
        }
        let mut plan = self.case.plan(&Desk {
            only: seat.only,
            seat: seat.seat && !self.blocked,
            tools_allowed: !partial && !self.blocked,
            files_available,
            repeat,
            released: self.item.released_at.is_some(),
            load: seat.load,
            pick: seat.pick,
        });
        if let Some(stage) = self.case.split().map(|run| run.stage_id.clone()) {
            self.hold_for_children(&stage, &mut plan);
        }
        let stages = &self.case.definition.stages;
        let empty = plan.status == ItemStatus::Done && stages.iter().any(|s| s.level.is_some());
        if self.item.pipeline_revision_id.is_none() && (empty || !self.case.runs.is_empty()) {
            self.pin();
        }
        if self.item.pipeline_revision_id.is_some() {
            self.item.status = plan.status;
        }
        if plan.released {
            self.item.released_at.get_or_insert(self.case.now);
        }
        self.remember(&plan, partial);
        plan
    }

    fn hold_for_children(&self, stage: &str, plan: &mut Plan) {
        if self.blocked {
            for wait in plan.waiting.iter_mut().filter(|by| by.reason == W::Seat) {
                wait.reason = W::Needs;
            }
            if plan.status == ItemStatus::Done {
                plan.status = ItemStatus::Running;
                plan.wait((stage, ""), W::Needs, None);
            }
        }
        plan.released = plan.status == ItemStatus::Done;
    }

    fn wait_on_item(&mut self, reason: W, until: Option<DateTime<Utc>>, partial: bool) -> Plan {
        let mut plan = Plan {
            status: self.item.status,
            ..Plan::default()
        };
        plan.wait(("", ""), reason, until);
        if !partial {
            self.remember(&plan, false);
        }
        plan
    }

    fn remember(&mut self, plan: &Plan, partial: bool) {
        let old = self.before.status_reason.as_ref();
        let old = old.and_then(|v| v["waiting"].as_array());
        let mut reason = Map::new();
        if plan.status == ItemStatus::Failed
            && self.case.spec.input.get("lane").is_some()
            && let Some(run) = self
                .case
                .runs
                .iter()
                .rev()
                .find(|r| r.ended(Outcome::Stopped) && r.revoked_at.is_none())
            && let Some(error) = run.evidence["error"].as_str()
        {
            reason.insert("error".to_owned(), json!(error));
        }
        if !plan.waiting.is_empty() {
            let mut waits = Vec::new();
            for w in &plan.waiting {
                let mut entry = json!(w);
                let same = |v: &&Value| v["stage"] == w.stage && v["key"] == w.key;
                let mut past = old.into_iter().flatten().filter(same);
                if partial
                    && w.reason == W::Seat
                    && let Some(previous) = past.next()
                {
                    waits.push(previous.clone());
                    continue;
                }
                let before = past.find(|v| v["reason"] == entry["reason"]);
                let since = before.and_then(|v| v["since"].as_i64());
                entry["since"] = json!(since.unwrap_or_else(|| self.case.now.timestamp_micros()));
                if w.reason.action().is_some() {
                    entry["alerted"] =
                        json!(since.is_some() && before.is_some_and(|v| v["alerted"] == true));
                }
                waits.push(entry);
            }
            reason.insert("waiting".to_owned(), Value::Array(waits));
        }
        if self.blocked {
            reason.insert("blocked_by".to_owned(), json!(self.needs));
        }
        self.item.status_reason = (!reason.is_empty()).then_some(Value::Object(reason));
    }

    fn explain_stop(&mut self) {
        let runs = self.case.runs.iter();
        let stops = runs.filter(|run| run.ended(Outcome::Stopped) && run.revoked_at.is_none());
        let last = stops.max_by_key(|run| run.settled_at);
        let last = last.filter(|_| self.item.status == ItemStatus::Failed);
        let why = last.and_then(Run::stop_reason);
        let old = self.item.status_reason.as_ref().and_then(Value::as_object);
        let mut reason = old.cloned().unwrap_or_default();
        reason.remove("stopped");
        reason.extend(why.map(|why| ("stopped".to_owned(), json!(why))));
        self.item.status_reason = (!reason.is_empty()).then_some(Value::Object(reason));
    }

    fn place(&mut self) {
        if matches!(
            self.item.status,
            ItemStatus::Running | ItemStatus::NeedsDecision
        ) && let Some(stage) = self.case.board_stage(&self.case.board())
        {
            self.item.board_stage.clone_from(&stage.id);
        }
    }

    pub(super) async fn save(&mut self, conn: &mut PgConnection, actor: &str) -> Result<()> {
        self.item.cap_usd = self.case.cap_usd;
        self.place();
        self.explain_stop();
        if self.project.paid_cap_usd != self.case.paid_cap_usd {
            self.project.paid_cap_usd = self.case.paid_cap_usd;
            write(conn, &self.project).await?;
            let cap = json!({"paid_cap_usd": self.project.paid_cap_usd});
            record(conn, self.item.at(), "cap_confirmed", actor, cap).await?;
        }
        let known: HashMap<Uuid, &Run> = self.stored.iter().map(|run| (run.id, run)).collect();
        let starting = self.item.eval.is_none()
            && self.before.pipeline_revision_id.is_none()
            && self.item.pipeline_revision_id.is_some()
            && !self.case.runs.is_empty();
        let trial = if starting {
            let p = &self.project;
            pipelines::trial(conn, &p.id, p.pipeline_revision)
                .await?
                .and_then(|(trial, _, failed)| (!failed).then_some(trial))
        } else {
            brief_trial(&self.stored, self.case.revision_id).cloned()
        };
        for run in &mut self.case.runs {
            if let Some(by) = &trial
                && (starting || by["stage"] == run.stage_id)
                && !known.contains_key(&run.id)
            {
                run.evidence["brief_trial"] = by.clone();
            }
            if run.state == State::Settled && known.get(&run.id).is_some_and(|old| old.open()) {
                record_thread_host(conn, run).await?;
            }
            if !known.contains_key(&run.id)
                && let Some(by) = &self.workspace
                && let Some(hash) = tag(by, run)
            {
                run.evidence[TOOL_HASH] = json!(hash);
                if self.case.spec.input["landing_metrics"].is_null()
                    && run.executor.landing_rules(by).is_some()
                {
                    run.evidence["landing_metrics"] = json!("unknown");
                }
            }
        }
        let runs = self.case.runs.iter();
        let (old, new): (Vec<_>, Vec<_>) = runs
            .filter(|run| known.get(&run.id) != Some(run))
            .partition(|run| known.contains_key(&run.id));
        let clock = if self.item.board_stage == self.before.board_stage
            && (!old.is_empty()
                || !new.is_empty()
                || self.item.status_reason != self.before.status_reason
                || self.item.status != self.before.status)
        {
            Some(PhaseClock::read(conn, vec![self.item.uid]).await?)
        } else {
            None
        };
        store(conn, &old, &new).await?;
        let thread = |run: &Run| run.evidence["thread_id"].clone();
        if old.iter().any(|run| thread(run) != thread(known[&run.id])) {
            sqlx::query(
                "SELECT adk_notify_dashboard('project_item', id, project_id, 'updated', revision,
                     jsonb_build_object('board_stage', board_stage))
                 FROM project_items WHERE uid = $1 AND eval IS NULL",
            )
            .bind(self.item.uid)
            .execute(&mut *conn)
            .await?;
        }
        for run in old.into_iter().chain(new) {
            let at = Place {
                run: Some(run.id),
                ..self.item.at()
            };
            let was = known.get(&run.id).map(|run| (run.state, run.outcome));
            let changed = json!({
                "stage": run.stage_id, "key": run.instance_key, "attempt": run.attempt,
                "kind": run.kind, "was": was, "state": run.state, "outcome": run.outcome,
            });
            record(conn, at, "run_changed", actor, changed).await?;
            if was.is_none_or(|(state, _)| state != State::Settled)
                && run.ended(Outcome::Passed)
                && let Some((url, number)) = landed(run, self.item.repo.as_deref())
            {
                items::land(conn, self.item.uid, (&url, number)).await?;
            }
        }
        for (kind, note) in self.notes.drain(..) {
            record(conn, self.item.at(), kind, actor, note).await?;
        }
        if self.item != self.before {
            items::write(conn, &self.item).await?;
        }
        if let Some(clock) = clock {
            clock.sync(conn).await?;
        }
        if self.item == self.before {
            return Ok(());
        }
        if self.item.status != self.before.status {
            let status = json!({"status": self.item.status, "reason": self.item.status_reason});
            record(conn, self.item.at(), "item_status", actor, status).await?;
        }
        if self.item.status == ItemStatus::Draft {
            items::refresh(conn, &[self.item.uid], actor).await?;
        }
        if self.item.released_at != self.before.released_at {
            let followers = items::followers(conn, self.item.uid).await?;
            items::refresh(conn, &followers, actor).await?;
        }
        Ok(())
    }
}

fn landed(run: &Run, repo: Option<&str>) -> Option<(String, i64)> {
    let mut drafts = run.outputs.iter().flatten();
    let url = drafts.find_map(|draft| draft.outputs.get("pr")?.value.as_ref()?["url"].as_str())?;
    pull_request(url, repo?)
}

fn row(run: &&Run) -> Value {
    let mut row = json!(run);
    row["owner"] = json!("server");
    row["input_digest"] = json!(format!("\\x{}", run.input_digest));
    row
}

async fn store(conn: &mut PgConnection, old: &[&Run], new: &[&Run]) -> Result<()> {
    if !old.is_empty() {
        sqlx::query(
            "UPDATE stage_runs r
             SET (input, executor, control_epoch, state, node_id, evidence, handle, resource,
                  resource_held, batch_id, cost_usd, outcome, outputs, picked, accepted_by, revoked_at, verdict,
                  failures, check_after, deadline_at, started_at, settled_at) =
                 (n.input, n.executor, n.control_epoch, n.state, n.node_id, n.evidence, n.handle,
                  n.resource, n.resource_held, n.batch_id, n.cost_usd, n.outcome, n.outputs, n.picked,
                  n.accepted_by, n.revoked_at, n.verdict, n.failures, n.check_after, n.deadline_at,
                  n.started_at, n.settled_at)
             FROM jsonb_populate_recordset(NULL::stage_runs, $1) n WHERE r.id = n.id",
        )
        .bind(Json(old.iter().map(row).collect::<Vec<_>>()))
        .execute(&mut *conn)
        .await?;
    }
    if !new.is_empty() {
        sqlx::query(
            "INSERT INTO stage_runs SELECT * FROM jsonb_populate_recordset(NULL::stage_runs, $1)",
        )
        .bind(Json(new.iter().map(row).collect::<Vec<_>>()))
        .execute(conn)
        .await?;
    }
    Ok(())
}

pub async fn views(
    conn: &mut PgConnection,
    project: &str,
    item: Option<&str>,
    workspaces: &Workspaces,
) -> Result<Vec<ItemView>> {
    let items = items::all(conn, project, item).await?;
    let project = find(conn, project).await?;
    let opened = load(conn, &project, items, workspaces).await?;
    Ok(opened.into_iter().map(Open::view).collect())
}

pub async fn refresh_board_stages(
    tx: &mut PgConnection,
    workspaces: &Workspaces,
    project: &Project,
    actor: &str,
) -> Result<()> {
    let uids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT uid FROM project_items
         WHERE project_id = $1 AND status IN ('running', 'needs_decision')",
    )
    .bind(&project.id)
    .fetch_all(&mut *tx)
    .await?;
    let items = items::locked(tx, &project.id, &uids).await?;
    for mut open in load(tx, project, items, workspaces).await? {
        open.save(tx, actor).await?;
    }
    Ok(())
}

pub async fn live(pool: &PgPool, workspaces: &Workspaces) -> Result<Vec<Open>> {
    let mut conn = pool.acquire().await?;
    let rows: Vec<(Json<Project>, Json<Vec<Item>>)> = sqlx::query_as(
        "SELECT to_jsonb(p), jsonb_agg(i ORDER BY
             i.eval IS NOT NULL, i.priority NULLS LAST, i.roi DESC NULLS LAST,
             (SELECT COUNT(*) FROM project_item_deps e WHERE e.depends_on_uid = i.uid) DESC, i.id)
         FROM project_items i JOIN projects p ON p.id = i.project_id
         WHERE (p.status = 'active' AND p.control = 'running'
                AND (i.status IN ('ready', 'waiting', 'running', 'needs_decision') OR i.hold_condition IS NOT NULL))
            OR EXISTS (SELECT 1 FROM stage_runs r WHERE r.item_uid = i.uid AND r.state <> 'settled')
         GROUP BY p.id ORDER BY p.id",
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut opened = Vec::new();
    for (Json(project), Json(items)) in rows {
        match load(&mut conn, &project, items, workspaces).await {
            Ok(found) => opened.extend(found),
            Err(error) => tracing::warn!(project = %project.id, %error, "project not read"),
        }
    }
    Ok(opened)
}

pub async fn look(pool: &PgPool, workspaces: &Workspaces, run: Uuid) -> Result<Open> {
    let uid = item_of(pool, run).await?;
    let mut tx = pool.begin().await?;
    let open = open(&mut tx, uid, false, workspaces).await?;
    tx.rollback().await?;
    Ok(open)
}

pub async fn callable(pool: &PgPool, node: &str) -> Result<Vec<(Run, String)>> {
    let rows: Vec<(Json<Run>, String)> = sqlx::query_as(concat!(
        "SELECT to_jsonb(r) || jsonb_build_object('input_digest', encode(r.input_digest, 'hex')),
                w.workspace_id
         FROM stage_runs r JOIN project_items i ON i.uid = r.item_uid
         JOIN projects p ON p.id = i.project_id
         JOIN project_pipeline_revisions v ON v.id = r.pipeline_revision_id
         JOIN projects w ON w.id = v.project_id
         WHERE ((r.node_id IS NULL OR r.node_id = $1) AND r.executor->>'type' = 'tool'
                OR r.node_id LIKE 'cloud:%' AND r.executor->>'type' = 'agent')
           AND (r.executor->>'type' = 'tool' AND r.node_id = $1 AND r.check_after IS NULL AND r.state <> 'settled' OR ",
        due!(),
        ") ORDER BY i.priority NULLS LAST, r.reserved_at"
    ))
    .bind(node)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(run, by)| (run.0, by)).collect())
}

async fn files_available(conn: &mut PgConnection, open: &Open) -> Result<bool> {
    let Some(repo) = &open.item.repo else {
        return Ok(true);
    };
    let Some(files) = items::target_files(&open.case.spec.input)? else {
        return Ok(true);
    };
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 7438))")
        .bind(repo)
        .execute(&mut *conn)
        .await?;
    let occupied: Vec<Json<Value>> = sqlx::query_scalar(
        "SELECT COALESCE(i.pinned_spec->'input', i.input) FROM project_items i
         WHERE i.repo = $1 AND i.uid <> $2 AND EXISTS (
             SELECT 1 FROM stage_runs r JOIN project_pipeline_revisions v ON v.id = r.pipeline_revision_id
             CROSS JOIN LATERAL jsonb_array_elements(v.definition->'stages') s
             WHERE r.item_uid = i.uid AND r.state <> 'settled' AND r.kind = 'work'
               AND r.executor->>'type' IN ('agent','tool') AND s->>'id' = r.stage_id AND NOT (s ? 'judges')
               AND (i.released_at IS NULL OR NOT EXISTS (
                   WITH RECURSIVE inputs(ref) AS (
                       SELECT jsonb_array_elements(r.input->'refs')
                       UNION
                       SELECT jsonb_array_elements(p.input->'refs') FROM inputs
                       JOIN stage_runs p ON p.id = (ref->>'run_id')::uuid
                   )
                   SELECT 1 FROM inputs WHERE ref->>'stage' = v.definition->>'release_after')))",
    )
    .bind(repo)
    .bind(open.item.uid)
    .fetch_all(conn)
    .await?;
    for Json(input) in occupied {
        let taken = items::target_files(&input)?.unwrap_or_default();
        if files.iter().any(|file| taken.contains(file)) {
            return Ok(false);
        }
    }
    Ok(true)
}

pub async fn plan(
    pool: &PgPool,
    workspaces: &Workspaces,
    uid: Uuid,
    seat: Seat<'_>,
    actor: &str,
) -> Result<(Plan, Vec<Run>)> {
    let mut tx = pool.begin().await?;
    let mut open = open(&mut tx, uid, true, workspaces).await?;
    let ask = open.startable_without_hold() && !open.blocked && open.workspace.is_some();
    let impossible =
        waiting::release_hold(&mut tx, &mut open.item, &mut open.case, ask, actor).await?;
    open.before
        .hold_condition
        .clone_from(&open.item.hold_condition);
    open.before.revision = open.item.revision;
    split::make(&mut tx, workspaces, &mut open, actor).await?;
    if seat.only.is_none() && open.project.live() && open.item.eval.is_none() {
        waiting::reconsider(&mut tx, &open.item, &mut open.case, open.blocked).await?;
    }
    let plan = if impossible {
        open.wait_on_item(W::HoldImpossible, None, false)
    } else {
        open.reserve(&mut tx, workspaces, seat).await?
    };
    open.save(&mut tx, actor).await?;
    tx.commit().await?;
    let mut runs = open.case.runs;
    runs.retain(|run| plan.reserved.contains(&run.id));
    Ok((plan, runs))
}

fn not_ready() -> ProjectError {
    conflict("stage_not_ready", "지금 시작할 수 있는 단계가 아닙니다.")
}

pub async fn change<T>(
    pool: &PgPool,
    workspaces: &Workspaces,
    uid: Uuid,
    whole: bool,
    actor: &str,
    act: impl FnOnce(&mut Open) -> Result<T>,
) -> Result<(T, Plan)> {
    let mut tx = pool.begin().await?;
    let mut open = open(&mut tx, uid, whole, workspaces).await?;
    let changed = change_open(&mut tx, &mut open, actor, act).await?;
    tx.commit().await?;
    close_down(pool, &open.project.id).await?;
    Ok(changed)
}

pub async fn change_open<T>(
    conn: &mut PgConnection,
    open: &mut Open,
    actor: &str,
    act: impl FnOnce(&mut Open) -> Result<T>,
) -> Result<(T, Plan)> {
    waiting::current_review(conn, &open.item, &mut open.case, open.blocked).await?;
    let done = act(open)?;
    let stopping = open.project.control == Control::Stopping;
    let reviewing = |r: &&Run| r.open() && r.evidence["hold_review"].is_object();
    if let Some(old) = open.stored.iter().find(reviewing)
        && let Some(run) = open.case.runs.iter().find(|r| r.id == old.id).cloned()
    {
        if run.ended(Outcome::Stopped) {
            open.item.status = ItemStatus::Failed;
        } else if run.ended(Outcome::Granted) {
            open.project.editable()?;
            if run.evidence["hold_review"]["split"].is_string() {
                split::again(conn, open, &run, actor).await?;
            } else {
                let edges = (&mut open.needs, &mut open.blocked);
                waiting::apply(conn, &mut open.item, edges, run, actor).await?;
            }
        }
    }
    if stopping || open.item.over() {
        open.case.halt(false);
    }
    let plan = open.replan(NO_SEAT);
    open.save(conn, actor).await?;
    Ok((done, plan))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Asked {
    pub stage: String,
    #[serde(default)]
    pub key: String,
    pub question: String,
    pub options: Vec<AskOption>,
}

pub async fn ask(
    pool: &PgPool,
    workspaces: &Workspaces,
    uid: Uuid,
    asked: Asked,
    actor: &str,
) -> Result<Run> {
    let ask = |open: &mut Open| {
        if !open.startable() {
            return Err(not_ready());
        }
        let place = (&*asked.stage, &*asked.key);
        Ok(open.case.ask(place, asked.question, asked.options)?)
    };
    let (id, _) = change(pool, workspaces, uid, false, actor, ask).await?;
    get(pool, id).await
}

pub async fn ask_person(
    conn: &mut PgConnection,
    workspaces: &Workspaces,
    uid: Uuid,
    question: String,
    actor: &str,
) -> Result<()> {
    let mut open = open(conn, uid, true, workspaces).await?;
    let ask = |open: &mut Open| {
        if !open.startable() {
            return Err(not_ready());
        }
        Ok(open.case.ask_next(question)?)
    };
    change_open(conn, &mut open, actor, ask).await?;
    Ok(())
}

pub(super) async fn busy(conn: &mut PgConnection, project: &str) -> Result<Vec<Uuid>> {
    let rows = sqlx::query_scalar(
        "SELECT uid FROM project_items i WHERE project_id = $1 AND EXISTS (
             SELECT 1 FROM stage_runs r WHERE r.item_uid = i.uid AND r.state <> 'settled')
         ORDER BY uid",
    );
    Ok(rows.bind(project).fetch_all(conn).await?)
}

#[derive(sqlx::FromRow)]
pub struct ThreadSession {
    pub lane_review: Option<bool>,
    pub cwd: Option<String>,
    pub project_profile: Option<String>,
    pub node_id: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    scoped: bool,
}

impl ThreadSession {
    pub fn launch_settings(
        &self,
        (model, effort): (Option<String>, Option<String>),
    ) -> (Option<String>, Option<String>) {
        (self.model.clone().or(model), self.effort.clone().or(effort))
    }
}

pub async fn thread_session<'e>(
    pool: impl sqlx::PgExecutor<'e>,
    (thread, parent): (u64, u64),
    (agent, provider): (&str, &str),
) -> anyhow::Result<Option<ThreadSession>> {
    let mut rows = sqlx::query_as::<_, ThreadSession>(
        "SELECT node_id, evidence->>'cwd' AS cwd, executor->>'model' AS model, executor->>'effort' AS effort,
            evidence->>'project_profile' AS project_profile, evidence->>'lane_role' = 'review' AS lane_review,
            evidence->>'parent' = $2 AND executor->>'provider' = $3 AND executor->>'agent' = $4 AS scoped
         FROM stage_runs WHERE state <> 'settled' AND evidence->>'thread_id' = $1
           AND (evidence ? 'cwd' OR evidence ? 'parent') LIMIT 2",
    ).bind(thread.to_string()).bind(parent.to_string()).bind(provider).bind(agent).fetch_all(pool).await?;
    let valid = |r: &ThreadSession| {
        r.scoped
            && r.cwd
                .as_deref()
                .is_none_or(|cwd| std::path::Path::new(cwd).is_dir())
    };
    let scoped = rows.len() <= 1 && rows.iter().all(valid);
    anyhow::ensure!(scoped, "invalid stage thread");
    Ok(rows.pop())
}

async fn record_thread_host(conn: &mut PgConnection, run: &mut Run) -> Result<()> {
    let (Some(thread), Some(agent), Some(start)) = (
        run.evidence["thread_id"].as_str(),
        run.agent(),
        run.started_at,
    ) else {
        return Ok(());
    };
    let host = sqlx::query_scalar::<_, String>(
        "SELECT instance_id FROM sessions
         WHERE thread_channel_id = $1 AND agent_id = $2 AND provider = $3
           AND last_heartbeat >= $4 AND created_at <= $5 AND instance_id IS NOT NULL
         ORDER BY last_heartbeat DESC, id DESC LIMIT 1",
    )
    .bind(thread)
    .bind(&agent.agent)
    .bind(&agent.provider)
    .bind(start)
    .bind(run.settled_at)
    .fetch_optional(conn)
    .await?;
    if let Some(host) = host {
        run.evidence["session"] = json!({"host": host});
    }
    Ok(())
}

pub async fn active_project_thread(pool: &PgPool, channel: u64) -> sqlx::Result<bool> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT FROM stage_runs r JOIN project_items i ON i.uid = r.item_uid
             WHERE r.state <> 'settled' AND r.revoked_at IS NULL AND r.evidence->>'thread_id' = $1
               AND i.status NOT IN ('cancelled', 'done', 'failed')
               AND r.evidence->>'cancel' IS DISTINCT FROM 'true')",
    )
    .bind(channel.to_string())
    .fetch_one(pool)
    .await
}

pub async fn name_models(pool: &PgPool) -> Result<()> {
    sqlx::query(
        "UPDATE stage_runs r SET evidence = jsonb_set(r.evidence, '{model}', said.model)
         FROM (SELECT turn_id, jsonb_path_query_array(
                   events_json, '$[*].model ? (@ != \"<synthetic>\")')->-1 AS model
               FROM session_transcripts) said
         WHERE r.settled_at > NOW() - INTERVAL '1 day' AND NOT r.evidence ? 'model'
           AND said.turn_id = r.evidence->>'turn_id' AND said.model IS NOT NULL",
    )
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn close_down(pool: &PgPool, id: &str) -> Result<()> {
    let project = find(&mut *pool.acquire().await?, id).await?;
    if project.control != Control::Stopping {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    let mut project = lock(&mut tx, id).await?;
    let busy = busy(&mut tx, id).await?;
    let sessions = sessions(&mut tx, id).await?;
    if project.control != Control::Stopping || !busy.is_empty() || !sessions.is_empty() {
        return Ok(());
    }
    project.control = Control::Stopped;
    write(&mut tx, &project).await?;
    record(
        &mut tx,
        project.at(),
        "project_stopped",
        "server",
        json!({}),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

pub(super) async fn item_of(pool: &PgPool, run: Uuid) -> Result<Uuid> {
    let uid = sqlx::query_scalar("SELECT item_uid FROM stage_runs WHERE id = $1");
    let uid = uid.bind(run).fetch_optional(pool).await?;
    uid.ok_or_else(|| missing("run", run))
}

pub(super) fn holds_token(run: &Run, token: Option<&str>) -> Result<()> {
    if token.is_none() || run.evidence[TOKEN].as_str() != token {
        let rule = "이 실행을 맡은 쪽만 결과를 내거나 자원을 다룰 수 있습니다.";
        return Err(conflict("token_mismatch", rule));
    }
    Ok(())
}

pub enum Submission<'a> {
    Token(Option<&'a str>),
    Engine(&'a Run),
}

pub async fn submit<Missing>(
    pool: &PgPool,
    workspaces: &Workspaces,
    id: Uuid,
    source: Submission<'_>,
    report: &Value,
    actor: &str,
    (clean_review, missing_files): (
        impl FnOnce(&str, &str) -> bool + Send + 'static,
        impl FnOnce(String, Vec<String>) -> Missing,
    ),
) -> Result<(bool, Plan)>
where
    Missing: Future<Output = Option<Vec<String>>>,
{
    let uid = item_of(pool, id).await?;
    let mut tx = pool.begin().await?;
    let final_cloud = report["status"] != "pending"
        && matches!(&source, Submission::Engine(run) if run.cloud().is_some());
    let stopped = final_cloud && cloud_stopped(&mut tx).await?;
    let whole = split::lists(report);
    let mut open = open(&mut tx, uid, whole, workspaces).await?;
    let run = open.case.runs.iter().find(|run| run.id == id);
    let run = run.ok_or_else(|| missing("run", id))?;
    let lane = open.case.spec.input.get("lane").is_some();
    let token = match source {
        Submission::Engine(previous) if run.cloud().is_some() => {
            if !run.holds_cloud_lease(previous, open.case.now)
                || report["status"] != "pending"
                    && (stopped || !cloud_result_allowed(&open, workspaces, run))
            {
                return Err(conflict(
                    "cloud_lease_lost",
                    "클라우드 실행의 임대가 끝났거나 취소되었습니다.",
                ));
            }
            previous.evidence[TOKEN].as_str()
        }
        Submission::Engine(previous) if !lane || previous == run => {
            previous.evidence[TOKEN].as_str()
        }
        Submission::Token(token) if !lane && run.cloud().is_none() => token,
        _ => return Err(conflict("lane_turn", "레인은 해당 턴이 끝나야 종결합니다.")),
    };
    holds_token(run, token)?;
    if run.open()
        && report["status"] == "pending"
        && (report["question"]
            .as_str()
            .is_some_and(|text| !text.trim().is_empty())
            || report["options"]
                .as_array()
                .is_some_and(|options| !options.is_empty())
            || waiting::person_wait(&mut tx, report["reason"].as_str().unwrap_or_default()).await?)
        && !waiting::has_open_choice(&mut tx, id).await?
    {
        return Err(invalid(
            "waiting_decision_required",
            "사람에게 물을 때는 status: needs_decision, question, options로 결과를 내세요. pending은 자동 대기입니다.",
        ));
    }
    let def = &open.case.definition;
    let target = def.stage(&run.stage_id).and_then(Stage::judges);
    let commit = match target {
        Some(stage) => Some(run.review_commit(stage).unwrap_or_default()),
        None if run.evidence["lane_role"] == "review" => {
            open.case.spec.input["lane"]["head"].as_str()
        }
        None => None,
    };
    if let (true, Some(path), Some(commit)) = (run.open(), run.evidence["cwd"].as_str(), commit) {
        let path = path.to_owned();
        let commit = commit.to_owned();
        let check = move || clean_review(&path, &commit);
        if !tokio::task::spawn_blocking(check).await.unwrap_or(false) {
            return Err(conflict("target_changed", "리뷰 대상이 바뀌었습니다."));
        }
    }
    split::check(
        &mut tx,
        workspaces,
        &open,
        (run, report),
        actor,
        missing_files,
    )
    .await?;
    let checked = ci_evidence(&mut tx, &open, run, report).await?;
    let report = open.item.goal_report(checked.as_ref().unwrap_or(report))?;
    let settle = |open: &mut Open| Ok(open.case.settle(id, report)?);
    let changed = change_open(&mut tx, &mut open, actor, settle).await?;
    tx.commit().await?;
    close_down(pool, &open.project.id).await?;
    Ok(changed)
}

async fn ci_evidence(
    conn: &mut PgConnection,
    open: &Open,
    run: &Run,
    report: &Value,
) -> Result<Option<Value>> {
    let measures = &report["measures"];
    if run.executor.tool().map(String::as_str) != Some("ci_status")
        || report["status"] != "ok"
        || measures["required_failed"].as_u64().unwrap_or(0) == 0
        || measures["ci_failure_evidence"]["complete"] != true
    {
        return Ok(None);
    }
    let mut checked = report.clone();
    let evidence = &mut checked["measures"]["ci_failure_evidence"];
    let Some(repo) = open.item.repo.as_deref().filter(|repo| !repo.is_empty()) else {
        *evidence = Value::Null;
        return Ok(Some(checked));
    };
    let failures = Vec::<Failure>::deserialize(&report["failures"]).unwrap_or_default();
    let tests: BTreeSet<_> = failures.into_iter().flat_map(|by| by.tests).collect();
    let given = evidence["observations"].as_array().into_iter().flatten();
    let here = |by: &&Value| {
        let named = by["repo"].as_str();
        by["source"] == "main" && named.is_some_and(|name| name.eq_ignore_ascii_case(repo))
    };
    let mut observations: Vec<_> = given.filter(here).cloned().collect();
    let seen: Vec<(String, Uuid, Uuid, DateTime<Utc>)> = sqlx::query_as(
        "SELECT DISTINCT ON (t.test) t.test, r.id, i.uid, r.settled_at
         FROM stage_runs r JOIN project_items i ON i.uid = r.item_uid
         CROSS JOIN LATERAL jsonb_array_elements(CASE jsonb_typeof(r.failures)
             WHEN 'array' THEN r.failures ELSE '[]'::jsonb END) f
         CROSS JOIN LATERAL jsonb_array_elements_text(CASE jsonb_typeof(f->'tests')
             WHEN 'array' THEN f->'tests' ELSE '[]'::jsonb END) t(test)
         WHERE LOWER(i.repo) = LOWER($1) AND i.uid <> $2 AND i.eval IS NULL
           AND r.node_id IS NOT NULL AND r.outcome = 'failed' AND r.executor->>'tool' = 'ci_status'
           AND r.executor->>'type' = 'tool' AND r.verdict->'report'->>'status' = 'ok'
           AND jsonb_typeof(r.verdict->'report'->'measures'->'required_failed') = 'number'
           AND r.verdict->'report'->'measures'->'required_failed' > '0'::jsonb
           AND r.settled_at BETWEEN $4::TIMESTAMPTZ - INTERVAL '24 hours' AND $4
           AND t.test = ANY($3) ORDER BY t.test, r.settled_at DESC",
    )
    .bind(repo)
    .bind(run.item_uid)
    .bind(tests.into_iter().collect::<Vec<_>>())
    .bind(open.case.now)
    .fetch_all(conn)
    .await?;
    observations.extend(seen.into_iter().map(|(test, id, item, at)| {
        json!({"test": test, "repo": repo, "source": "item", "run_id": id, "item_uid": item, "failed_at": at})
    }));
    *evidence = json!({"complete": true, "repo": repo, "observations": observations});
    Ok(Some(checked))
}

#[cfg(any(test, feature = "test-support"))]
pub async fn choose(
    pool: &PgPool,
    workspaces: &Workspaces,
    id: Uuid,
    choice: &str,
    note: Option<&str>,
    actor: &str,
) -> Result<(bool, Plan)> {
    let uid = item_of(pool, id).await?;
    let choose = |open: &mut Open| Ok(open.case.choose(id, choice, note)?);
    change(pool, workspaces, uid, true, actor, choose).await
}

pub fn tag(by: &WorkspaceConfig, run: &Run) -> Option<String> {
    by.tool_hash(run.executor.tool()?)
}

pub fn registered<'a>(by: &'a WorkspaceConfig, run: &Run) -> Option<&'a Tool> {
    let same = run.evidence[TOOL_HASH] == json!(tag(by, run)?);
    by.tools.get(run.executor.tool()?).filter(|_| same)
}

pub async fn home(by: impl PgExecutor<'_>, run: &Run) -> Result<(Value, String)> {
    let home = sqlx::query_as(
        "SELECT r.definition, p.workspace_id
         FROM project_pipeline_revisions r JOIN projects p ON p.id = r.project_id WHERE r.id = $1",
    );
    Ok(home.bind(run.pipeline_revision_id).fetch_one(by).await?)
}

async fn mates(conn: &mut PgConnection, lead: Uuid, most: u32) -> Result<Vec<Mate>> {
    let mates = sqlx::query_as(concat!(
        "SELECT r.id, r.item_uid, i.project_id, i.eval IS NOT NULL AS evaluation
         FROM stage_runs r JOIN project_items i ON i.uid = r.item_uid
         JOIN projects p ON p.id = i.project_id
         JOIN project_pipeline_revisions v ON v.id = r.pipeline_revision_id
         JOIN projects w ON w.id = v.project_id
         JOIN stage_runs l ON l.id = $1 JOIN project_items li ON li.uid = l.item_uid
         JOIN project_pipeline_revisions lv ON lv.id = l.pipeline_revision_id
         JOIN projects lw ON lw.id = lv.project_id
         WHERE r.id = $1 OR (CASE WHEN l.resource_held THEN r.batch_id = l.batch_id
             ELSE NOT r.resource_held AND r.kind = l.kind
                  AND l.started_at IS NULL AND r.started_at IS NULL
                  AND r.executor = l.executor
                  AND r.evidence->'tool_hash' = l.evidence->'tool_hash'
                  AND w.workspace_id = lw.workspace_id AND i.repo IS NOT DISTINCT FROM li.repo END
             AND ",
        due!(),
        ") ORDER BY r.id <> $1, i.priority NULLS LAST, r.reserved_at LIMIT $2"
    ));
    let mates = mates.bind(lead).bind(i64::from(most));
    Ok(mates.fetch_all(conn).await?)
}

pub(super) async fn hold_resource_line(conn: &mut PgConnection, resource: &str) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('project_resource:' || $1))")
        .bind(resource)
        .execute(conn)
        .await?;
    Ok(())
}

pub struct InLine<'a> {
    pub resource: Option<&'a str>,
    pub since: DateTime<Utc>,
    pub who: String,
}

impl<'a> From<&'a Run> for InLine<'a> {
    fn from(run: &'a Run) -> Self {
        Self {
            resource: run.resource.as_deref(),
            since: run.reserved_at,
            who: run.id.to_string(),
        }
    }
}

pub async fn free(by: impl PgExecutor<'_>, seats: &Seats, place: InLine<'_>) -> Result<bool> {
    let Some(resource) = place.resource else {
        return Ok(true);
    };
    let taken: i64 = sqlx::query_scalar(
        "WITH lapsed AS (
             UPDATE sessions s SET resource_seat = NULL
             WHERE s.resource_seat->>'resource' = $1 AND s.resource_seat->'held' = 'true'
               AND ((s.resource_seat->>'rested_at')::TIMESTAMPTZ
                        < clock_timestamp() - make_interval(mins => $4)
                    OR EXISTS (SELECT FROM worker_nodes n WHERE n.instance_id = s.instance_id
                        AND n.last_heartbeat_at < clock_timestamp() - make_interval(mins => $4)))
             RETURNING s.id),
         line AS (
             SELECT id::TEXT AS who, CASE WHEN state = 'reserved' THEN reserved_at
                 ELSE (evidence->>'waiting_since')::TIMESTAMPTZ END AS since
             FROM stage_runs
             WHERE state <> 'settled' AND NOT resource_held
               AND CASE WHEN state = 'reserved' THEN resource
                   ELSE evidence->>'waiting_resource' END = $1
               AND (evidence->>'waiting_until')::TIMESTAMPTZ > clock_timestamp()
               AND evidence->'cancel' IS DISTINCT FROM 'true'::JSONB
               AND evidence->'node_strained' IS DISTINCT FROM 'true'::JSONB
             UNION ALL
             SELECT id::TEXT, (resource_seat->>'since')::TIMESTAMPTZ FROM sessions
             WHERE resource_seat->>'resource' = $1 AND resource_seat->'held' = 'false'
               AND (resource_seat->>'until')::TIMESTAMPTZ > clock_timestamp()
               AND resource_seat->'node_strained' IS DISTINCT FROM 'true'::JSONB)
         SELECT (SELECT COUNT(DISTINCT COALESCE(batch_id, id)) FROM stage_runs
                 WHERE resource = $1 AND resource_held)
              + (SELECT COUNT(*) FROM sessions WHERE resource_seat->>'resource' = $1
                 AND resource_seat->'held' = 'true' AND id NOT IN (SELECT id FROM lapsed))
              + (SELECT COUNT(*) FROM line WHERE (since, who) < ($2, $3))",
    )
    .bind(resource)
    .bind(place.since)
    .bind(place.who)
    .bind(REST_MINUTES)
    .fetch_one(by)
    .await?;
    let limit = seats.get(resource);
    Ok(limit.is_none_or(|limit| taken < i64::from(*limit)))
}

pub async fn consume(
    pool: &PgPool,
    workspaces: &Workspaces,
    seats: &Seats,
    id: Uuid,
    node: &str,
) -> Result<Vec<Run>> {
    consume_expected(pool, workspaces, seats, id, node, None).await
}

pub async fn consume_expected(
    pool: &PgPool,
    workspaces: &Workspaces,
    seats: &Seats,
    id: Uuid,
    node: &str,
    expected: Option<&Option<String>>,
) -> Result<Vec<Run>> {
    consume_for(pool, workspaces, seats, id, node, expected, false).await
}

pub async fn consume_cloud(
    pool: &PgPool,
    workspaces: &Workspaces,
    seats: &Seats,
    id: Uuid,
    node: &str,
) -> Result<Vec<Run>> {
    let assigned = Some(node.to_owned());
    consume_for(pool, workspaces, seats, id, node, Some(&assigned), true).await
}

async fn consume_for(
    pool: &PgPool,
    workspaces: &Workspaces,
    seats: &Seats,
    id: Uuid,
    node: &str,
    expected: Option<&Option<String>>,
    cloud: bool,
) -> Result<Vec<Run>> {
    let mut tx = pool.begin().await?;
    let lead = one(&mut tx, id).await?;
    if cloud != node.starts_with("cloud:") || cloud != lead.cloud().is_some() {
        return Ok(Vec::new());
    }
    if lead.executor == Executor::Decision {
        return Err(invalid("decision_needs_choice", lead.stage_id));
    }
    let (definition, workspace) = home(&mut *tx, &lead).await?;
    let definition = pipelines::parse(&definition)?;
    let (by, name) = (workspaces.get(&workspace), lead.executor.tool());
    let tool = by.and_then(|by| registered(by, &lead));
    if tool.is_none() && name.is_some() {
        let refused = conflict("tool_changed", "등록 도구가 예약할 때와 다릅니다.");
        return Err(refused.with_context("tool", name));
    }
    let most = tool.and_then(|tool| tool.batch_max).unwrap_or(1);
    let mates = mates(&mut tx, id, most).await?;
    let mut projects: Vec<_> = mates.iter().map(|mate| &mate.project_id).collect();
    projects.sort();
    projects.dedup();
    let mut caps = BTreeMap::new();
    for project in projects {
        let held = lock(&mut tx, project).await?;
        caps.insert(held.id, held.max_active_items.max(0) as usize);
    }
    let mut items: Vec<_> = mates.iter().map(|mate| mate.item_uid).collect();
    items.sort();
    items.dedup();
    let locked: Vec<(Uuid, String, bool)> = sqlx::query_as(
        "SELECT uid, project_id, eval IS NOT NULL FROM project_items
         WHERE uid=ANY($1) ORDER BY uid FOR UPDATE",
    )
    .bind(&items)
    .fetch_all(&mut *tx)
    .await?;
    if mates.iter().any(|mate| {
        !locked.iter().any(|(uid, project, eval)| {
            *uid == mate.item_uid && project == &mate.project_id && *eval == mate.evaluation
        })
    }) {
        return Err(conflict("run_moved", "일감의 소속이 바뀌었습니다."));
    }
    if let Some(resource) = &lead.resource {
        hold_resource_line(&mut tx, resource).await?;
    }
    let ids: Vec<_> = mates.iter().map(|mate| mate.id).collect();
    let due: Vec<Json<Run>> = runs!(concat!(
        "JOIN project_items i ON i.uid = r.item_uid JOIN projects p ON p.id = i.project_id
         WHERE r.id = ANY($1) AND (r.node_id IS NULL OR r.node_id = $2) AND ",
        due!()
    ))
    .bind(&ids)
    .bind(node)
    .fetch_all(&mut *tx)
    .await?;
    let mut runs: Vec<Run> = due.into_iter().map(|run| run.0).collect();
    let Some(lead) = runs.iter().find(|run| run.id == id).cloned() else {
        return Err(conflict("run_not_ready", "이미 맡았거나 멈춘 실행입니다."));
    };
    if expected.is_some_and(|node| *node != lead.node_id)
        || cloud != lead.cloud().is_some()
        || lead.agent().is_some() && lead.waiting_resource().is_some()
    {
        return Ok(Vec::new());
    }
    if cloud && lead.state == State::Reserved {
        if !definition
            .stage(&lead.stage_id)
            .and_then(|stage| stage.timeout_min)
            .is_some_and(|minutes| minutes > 0)
        {
            return Ok(Vec::new());
        }
        let capacity = lead
            .cloud()
            .and_then(|name| by?.clouds.get(name))
            .map(|cloud| cloud.seats);
        let Some(capacity) = capacity else {
            return Ok(Vec::new());
        };
        let occupied: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FILTER (WHERE state <> 'reserved') FROM
               (SELECT state FROM stage_runs WHERE node_id = $1 AND state <> 'settled'
                ORDER BY id FOR UPDATE) AS cloud_seats",
        )
        .bind(node)
        .fetch_one(&mut *tx)
        .await?;
        if occupied >= i64::from(capacity) {
            return Ok(Vec::new());
        }
    }
    limit_new_items(&mut tx, &caps, &mates, &mut runs).await?;
    if !runs.iter().any(|run| run.id == id) {
        return Ok(Vec::new());
    }
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut *tx)
        .await?;
    if !lead.resource_held {
        let wait = tool.map_or(0, |tool| tool.batch_wait_s);
        let first = runs.iter().map(|run| run.reserved_at).min();
        let early = lead.started_at.is_none()
            && first.is_some_and(|first| now < first + Duration::seconds(wait.into()));
        if early && runs.len() < most as usize {
            return Ok(Vec::new());
        }
        let limited = lead.resource.iter().all(|name| seats.contains_key(name));
        if !limited || !free(&mut *tx, seats, (&lead).into()).await? {
            return Ok(Vec::new());
        }
        let batch = (most > 1).then(Uuid::new_v4);
        for run in &mut runs {
            run.resource_held = run.resource.is_some();
            run.batch_id = batch;
        }
    }
    let stage = definition.stage(&lead.stage_id);
    let minutes = stage.and_then(|stage| stage.timeout_min).map(i64::from);
    for run in &mut runs {
        if run.state == State::Reserved {
            run.state = State::Consumed;
            if let Some(fields) = run.evidence.as_object_mut() {
                fields.remove("waiting_resource");
                fields.remove("waiting_until");
                fields.remove(NODE_STRAINED);
            }
            if !cloud {
                run.evidence[TOKEN] = json!(hex::encode(rand::random::<[u8; 32]>()));
            }
            if cloud || run.node_id.is_none() || run.agent().is_none() {
                run.deadline_at = minutes.map(|minutes| now + Duration::minutes(minutes));
            }
        }
        run.node_id = Some(node.to_owned());
        if cloud {
            run.evidence[TOKEN] = json!(hex::encode(rand::random::<[u8; 32]>()));
            run.evidence["cloud_lease"] = json!(true);
            run.check_after = Some(now + Duration::minutes(15));
        } else {
            run.check_after = None;
        }
    }
    let clock = PhaseClock::read(&mut tx, runs.iter().map(|run| run.item_uid).collect()).await?;
    store(&mut tx, &runs.iter().collect::<Vec<_>>(), &[]).await?;
    clock.sync(&mut tx).await?;
    tx.commit().await?;
    Ok(runs)
}

async fn cloud_stopped(conn: &mut PgConnection) -> Result<bool> {
    sqlx::query("LOCK TABLE global_stop IN SHARE MODE")
        .execute(&mut *conn)
        .await?;
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM global_stop)")
            .fetch_one(conn)
            .await?,
    )
}

pub fn cloud_allowed(open: &Open, workspaces: &Workspaces, run: &Run) -> bool {
    let Some(name) = run.cloud() else {
        return false;
    };
    let Some(workspace) = open.workspace() else {
        return false;
    };
    let Some(cloud) = workspace.clouds.get(name) else {
        return false;
    };
    let Some(driver) = workspace.cloud_tool_hash(name) else {
        return false;
    };
    let current = workspaces
        .get(&open.project.workspace_id)
        .and_then(|by| by.cloud_tool_hash(name));
    if current.as_deref() != Some(driver.as_str()) {
        return false;
    }
    let stage = open.case.definition.stage(&run.stage_id);
    !open.project.private
        && !open.item.over()
        && open.item.eval.is_none()
        && open.item.issue_number.is_some_and(|issue| issue > 0)
        && open
            .item
            .repo
            .as_ref()
            .is_some_and(|repo| cloud.allows_repo(repo))
        && cloud.stages.contains(&run.stage_id)
        && run.agent().is_some_and(|by| by.provider == cloud.provider)
        && run.kind == Kind::Work
        && stage.is_some_and(|stage| stage.implements() && stage.timeout_min.is_some_and(|n| n > 0))
        && (run.evidence[crate::domain::pipeline::TOOL_INTENT] != true
            || run.evidence["cloud_driver"].as_str() == Some(driver.as_str())
                && run.evidence["cloud_repo"] == json!(open.item.repo)
                && run.evidence["cloud_issue"] == json!(open.item.issue_number)
                && run.evidence["cloud_item_id"] == json!(open.item.id)
                && run.evidence["cloud_project"] == json!(open.project.id))
}

fn cloud_result_allowed(open: &Open, workspaces: &Workspaces, run: &Run) -> bool {
    let finishing = open.project.control == Control::Stopping
        && open.project.stop_mode == Some(crate::domain::pipeline::StopMode::Finish)
        && run.evidence[crate::domain::pipeline::TOOL_INTENT] == true;
    cloud_allowed(open, workspaces, run)
        && (open.admits(run) || finishing)
        && run.evidence["cancel"] != true
}

pub async fn cloud_writable(pool: &PgPool, workspaces: &Workspaces, claim: &Run) -> Result<bool> {
    let mut tx = pool.begin().await?;
    if cloud_stopped(&mut tx).await? {
        return Ok(false);
    }
    let open = open(&mut tx, claim.item_uid, false, workspaces).await?;
    let Some(run) = open.case.runs.iter().find(|run| run.id == claim.id) else {
        return Ok(false);
    };
    Ok(run.holds_cloud_lease(claim, open.case.now) && cloud_result_allowed(&open, workspaces, run))
}

pub async fn begin_cloud(
    pool: &PgPool,
    workspaces: &Workspaces,
    claim: &Run,
    base: &str,
    driver: &str,
    allowed: impl FnOnce(&Open, &Run) -> bool,
) -> Result<bool> {
    let mut tx = pool.begin().await?;
    if cloud_stopped(&mut tx).await? {
        return Ok(false);
    }
    let mut open = open(&mut tx, claim.item_uid, false, workspaces).await?;
    let Some(run) = open.case.runs.iter().find(|run| run.id == claim.id) else {
        return Ok(false);
    };
    let now = open.case.now;
    let current_driver = run
        .cloud()
        .and_then(|name| open.workspace()?.cloud_tool_hash(name));
    if !run.holds_cloud_lease(claim, now)
        || !open.admits(run)
        || !cloud_allowed(&open, workspaces, run)
        || run.evidence["cancel"] == true
        || run.evidence[crate::domain::pipeline::TOOL_INTENT] == true
        || run.handle.is_some()
        || run.started_at.is_some()
        || run.deadline_at.is_none_or(|at| at <= now)
        || run.evidence["cloud_base"].as_str() != Some(base)
        || run.evidence["cloud_repo"] != json!(open.item.repo)
        || current_driver.as_deref() != Some(driver)
        || !allowed(&open, run)
    {
        return Ok(false);
    }
    let start = |open: &mut Open| {
        let run = open
            .case
            .runs
            .iter_mut()
            .find(|run| run.id == claim.id)
            .ok_or_else(|| missing("run", claim.id))?;
        run.evidence["cloud_issue"] = json!(open.item.issue_number);
        run.evidence["cloud_item_id"] = json!(open.item.id);
        run.evidence["cloud_project"] = json!(open.project.id);
        run.evidence["cloud_base"] = json!(base);
        run.evidence["cloud_driver"] = json!(driver);
        run.evidence["cloud_sent_at"] = json!(now);
        run.evidence[crate::domain::pipeline::TOOL_INTENT] = json!(true);
        Ok(())
    };
    change_open(&mut tx, &mut open, "server", start).await?;
    tx.commit().await?;
    Ok(true)
}

pub(super) async fn one(conn: &mut PgConnection, id: Uuid) -> Result<Run> {
    let run: Option<Json<Run>> = runs!("WHERE id = $1").bind(id).fetch_optional(conn).await?;
    run.map(|run| run.0).ok_or_else(|| missing("run", id))
}

fn redacted(mut run: Run) -> Run {
    if let Some(evidence) = run.evidence.as_object_mut() {
        evidence.remove(TOKEN);
    }
    run
}

pub async fn get(pool: &PgPool, id: Uuid) -> Result<Run> {
    let mut conn = pool.acquire().await?;
    let mut run = redacted(one(&mut conn, id).await?);
    if run.state == State::Settled
        && run.evidence["session"].is_null()
        && let Some(thread) = run.evidence["thread_id"].as_str()
        && let Some(turn) = run.evidence["turn_id"].as_str()
    {
        let host = sqlx::query_scalar::<_, String>(
            "SELECT s.instance_id FROM transcript_records t JOIN sessions s USING (session_key)
             WHERE t.turn_id = $1 AND s.thread_channel_id = $2 AND s.created_at <= $3
               AND s.instance_id IS NOT NULL",
        )
        .bind(turn)
        .bind(thread)
        .bind(run.settled_at)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(host) = host {
            run.evidence["session"] = json!({"host": host});
        }
    }
    Ok(run)
}

pub async fn since(
    pool: &PgPool,
    stage: Option<&str>,
    since: Option<DateTime<Utc>>,
) -> Result<Vec<Run>> {
    let runs: Vec<Json<Run>> = runs!(
        "WHERE ($1::TEXT IS NULL OR stage_id = $1)
           AND ($2::TIMESTAMPTZ IS NULL OR reserved_at >= $2)
         ORDER BY reserved_at DESC LIMIT 200"
    )
    .bind(stage)
    .bind(since)
    .fetch_all(pool)
    .await?;
    Ok(runs.into_iter().map(|run| redacted(run.0)).collect())
}

#[derive(Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
pub struct ProjectTimelineRun {
    id: Uuid,
    stage_id: String,
    name: String,
    round: i64,
    repeats: bool,
    had_failure: bool,
    automatic: bool,
    decision: bool,
    start: DateTime<Utc>,
    end: Option<DateTime<Utc>>,
    outcome: Option<Outcome>,
    returned: bool,
}

#[derive(Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
pub struct ProjectTimelineItem {
    project_id: String,
    id: String,
    title: String,
    issue_number: Option<i64>,
    status: ItemStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    user_stopped: Option<bool>,
    first_at: Option<DateTime<Utc>>,
    last_at: Option<DateTime<Utc>>,
    runs: Vec<ProjectTimelineRun>,
}

pub async fn timeline(
    pool: &PgPool,
    workspace: Option<&str>,
    project: Option<&str>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<ProjectTimelineItem>> {
    if workspace.is_some() == project.is_some() || to <= from || to - from > Duration::days(7) {
        return Err(invalid(
            "timeline_range",
            "워크스페이스나 프로젝트 하나와 7일 이내의 기간을 고르세요.",
        ));
    }
    let items = sqlx::query_scalar::<_, Json<ProjectTimelineItem>>(
        concat!("WITH items AS (
            SELECT i.uid, i.project_id, i.id, i.title, i.issue_number, i.status, f.user_stopped
            FROM project_items i JOIN projects p ON p.id = i.project_id
            ", super::phases::latest_stop!(), "
            WHERE i.eval IS NULL AND (p.id = $2 OR (p.workspace_id = $1 AND p.status <> 'archived'))
         ), history AS (
            SELECT r.item_uid, r.id, r.stage_id, r.pipeline_revision_id, r.reserved_at,
                CASE WHEN r.outcome = 'not_started' THEN NULL
                     WHEN r.owner = 'coord' OR r.executor->>'type' = 'decision' THEN r.reserved_at
                     ELSE r.started_at END AS began,
                r.settled_at, r.outcome, r.revoked_at IS NOT NULL AS returned,
                r.executor->>'type' IS NOT DISTINCT FROM 'tool' AS automatic,
                r.executor->>'type' IS NOT DISTINCT FROM 'decision' AS decision,
                count(*) FILTER (WHERE r.kind = 'work' AND r.outcome IS DISTINCT FROM 'not_started')
                    OVER (stage ORDER BY r.attempt) AS round,
                count(*) FILTER (WHERE r.kind = 'work' AND r.outcome IS DISTINCT FROM 'not_started')
                    OVER stage > 1 AS repeats,
                bool_or(coalesce(r.outcome IN ('failed','rejected','errored'), false)) OVER stage AS had_failure
            FROM stage_runs r JOIN items i ON i.uid = r.item_uid
            WHERE r.kind <> 'skip' AND coalesce(r.outcome, '') NOT IN ('cancelled','superseded')
            WINDOW stage AS (PARTITION BY r.item_uid, r.stage_id, r.instance_key)
         ), spans AS (
            SELECT item_uid, coalesce(min(began), min(reserved_at)) AS first_at,
                   CASE WHEN bool_and(settled_at IS NOT NULL) THEN max(settled_at) END AS last_at
            FROM history GROUP BY item_uid
         ), visible AS (
            SELECT h.item_uid, jsonb_agg(jsonb_build_object(
                'id', h.id, 'stage_id', h.stage_id, 'name', coalesce((SELECT s->>'name' FROM jsonb_array_elements(v.definition->'stages') s
                    WHERE s->>'id' = h.stage_id), h.stage_id),
                'start', h.began, 'end', h.settled_at, 'outcome', h.outcome, 'returned', h.returned,
                'round', h.round, 'repeats', h.repeats, 'had_failure', h.had_failure,
                'automatic', h.automatic, 'decision', h.decision) ORDER BY h.began, h.id) AS runs
            FROM history h JOIN project_pipeline_revisions v ON v.id = h.pipeline_revision_id
            WHERE h.began < $4 AND (h.settled_at IS NULL OR h.settled_at > $3 OR h.began >= $3)
            GROUP BY h.item_uid
         )
         SELECT to_jsonb(i) - 'uid' || jsonb_build_object(
             'first_at', s.first_at, 'last_at', s.last_at, 'runs', coalesce(v.runs, '[]'))
         FROM items i LEFT JOIN spans s ON i.uid = s.item_uid LEFT JOIN visible v ON i.uid = v.item_uid
         ORDER BY i.project_id, i.id"),
    )
    .bind(workspace)
    .bind(project)
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await?;
    Ok(items.into_iter().map(|item| item.0).collect())
}
