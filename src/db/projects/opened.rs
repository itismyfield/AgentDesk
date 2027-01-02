use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Map, Value, json};
use sqlx::PgConnection;
use sqlx::types::Json;
use uuid::Uuid;

use super::error::Result;
use super::events::{Place, record};
use super::items::{self, Child, Item};
use super::phases::PhaseClock;
use super::{Control, Project, Workspaces, lock, missing, pipelines, share, write};
use crate::domain::pipeline::{
    Candidate, Case, Condition, Definition, Desk, ItemStatus, Kind, Outcome, Plan, Run, SPLIT,
    Stage, StageView, State, WaitReason as W, WorkspaceConfig,
};
use crate::utils::github_links::pull_request;

pub const TOOL_HASH: &str = "tool_hash";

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
    pub(super) workspace: Option<WorkspaceConfig>,
    pub(super) blocked: bool,
    pub(super) children: Vec<Child>,
    pub(super) before: Item,
    pub(super) stored: Vec<Run>,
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
pub(super) use runs;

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
    let children = items::children(conn, &project.id, &listed).await?;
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

    pub(super) fn startable_without_hold(&self) -> bool {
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

    pub(super) fn replan(&mut self, seat: Seat<'_>) -> Plan {
        self.replan_with((true, None), seat, true)
    }

    pub(super) fn replan_with(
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

    pub(super) fn wait_on_item(
        &mut self,
        reason: W,
        until: Option<DateTime<Utc>>,
        partial: bool,
    ) -> Plan {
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
        for index in 0..self.case.runs.len() {
            let (history, current) = self.case.runs.split_at_mut(index);
            let run = &mut current[0];
            if !known.contains_key(&run.id) && self.item.eval.is_none() && run.kind == Kind::Ask {
                Box::pin(super::waiting::join_device(conn, &self.item, run, history)).await?;
            }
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

pub(super) async fn store(conn: &mut PgConnection, old: &[&Run], new: &[&Run]) -> Result<()> {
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

pub fn tag(by: &WorkspaceConfig, run: &Run) -> Option<String> {
    by.tool_hash(run.executor.tool()?)
}
