use serde_json::{Map, Value, json};
use sqlx::types::Json;
use sqlx::{Acquire, PgConnection, PgPool, Postgres};
use uuid::Uuid;

use super::board::DONE;
use super::error::Result;
use super::events::{Place, record};
use super::items::{Item, ItemInput};
use super::runs::{Open, ask_person, busy, change_open, close_down, open};
use super::waiting::{Condition, Hold, validate};
use super::{
    Control, Project, StopMode, Workspaces, conflict, find, fresh, invalid, items, lock, missing,
    overlaid, pipelines, write,
};
use crate::domain::pipeline::{ItemStatus, Owner, Plan, Run};

#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub reason: String,
    pub expected_control_epoch: Option<i64>,
    pub expected_pipeline_revision: Option<i64>,
    pub expected_revision: Option<i64>,
}

impl From<&str> for Command {
    fn from(reason: &str) -> Self {
        Self {
            reason: reason.into(),
            ..Self::default()
        }
    }
}

impl Command {
    fn check(self, project: &Project) -> Result<String> {
        if self
            .expected_control_epoch
            .is_some_and(|epoch| project.control_epoch != epoch)
        {
            return Err(conflict(
                "control_epoch_conflict",
                "제어 세대가 바뀌었습니다.",
            ));
        }
        if let Some(expected) = self.expected_pipeline_revision {
            fresh("pipeline", expected, project.pipeline_revision)?;
        }
        if let Some(expected) = self.expected_revision {
            fresh("project", expected, project.revision)?;
        }
        Ok(self.reason)
    }
}

pub async fn stop(
    pool: &PgPool,
    workspaces: &Workspaces,
    id: &str,
    mode: StopMode,
    actor: &str,
    command: impl Into<Command>,
) -> Result<(Project, Vec<Uuid>)> {
    let mut tx = pool.begin().await?;
    let mut project = lock(&mut tx, id).await?;
    let reason = command.into().check(&project)?;
    if !project.allows_stop(mode) {
        return Err(conflict(
            "already_stopping",
            "이미 멈추는 중이거나 멈췄습니다.",
        ));
    }
    project.control = Control::Stopping;
    project.stop_mode = Some(mode);
    project.control_epoch += 1;
    write(&mut tx, &project).await?;
    let mut cancel = Vec::new();
    for uid in busy(&mut tx, id).await? {
        let mut open = open(&mut tx, uid, true, workspaces).await?;
        cancel.extend(open.case.halt(mode == StopMode::Immediate));
        open.save(&mut tx, actor).await?;
    }
    let stopping = json!({"mode": mode, "reason": reason, "epoch": project.control_epoch});
    record(&mut tx, project.at(), "project_stopping", actor, stopping).await?;
    tx.commit().await?;
    close_down(pool, id).await?;
    Ok((find(&mut *pool.acquire().await?, id).await?, cancel))
}

pub async fn resume(
    pool: &PgPool,
    id: &str,
    actor: &str,
    command: impl Into<Command>,
) -> Result<Project> {
    let mut tx = pool.begin().await?;
    let mut project = lock(&mut tx, id).await?;
    if project.control != Control::Stopped {
        return Err(conflict("not_stopped", "멈춘 프로젝트만 다시 시작합니다."));
    }
    let reason = command.into().check(&project)?;
    project.edit_at(&mut tx).await?;
    project.control = Control::Running;
    project.stop_mode = None;
    project.control_epoch += 1;
    write(&mut tx, &project).await?;
    record(
        &mut tx,
        project.at(),
        "project_resumed",
        actor,
        json!({"reason": reason}),
    )
    .await?;
    tx.commit().await?;
    Ok(project)
}

pub async fn own(
    pool: &PgPool,
    workspaces: &Workspaces,
    id: &str,
    (stage, owner): (&str, Owner),
    actor: &str,
    reason: &str,
) -> Result<Project> {
    let mut tx = pool.begin().await?;
    let mut project = lock(&mut tx, id).await?;
    project.editable()?;
    if pipelines::current(&mut tx, &project)
        .await?
        .stage(stage)
        .is_none()
    {
        return Err(missing("stage", stage));
    }
    let before = project.stage_owners.insert(stage.to_owned(), owner);
    write(&mut tx, &project).await?;
    for uid in busy(&mut tx, id).await? {
        let mut open = open(&mut tx, uid, true, workspaces).await?;
        open.case
            .release(|run| run.stage_id != stage || run.owner == owner);
        open.save(&mut tx, actor).await?;
    }
    let changed = json!({
        "stage": stage, "owner": owner, "was": before.unwrap_or_default(), "reason": reason,
        "epoch": project.control_epoch,
    });
    record(&mut tx, project.at(), "owner_changed", actor, changed).await?;
    tx.commit().await?;
    Ok(project)
}

pub async fn patch<'a>(
    pool: impl Acquire<'a, Database = Postgres>,
    workspaces: &Workspaces,
    (project, id): (&str, &str),
    expected: i64,
    patch: Map<String, Value>,
    actor: &str,
) -> Result<Item> {
    let mut tx = pool.begin().await?;
    let project = lock(&mut tx, project).await?;
    project.edit_at(&mut tx).await?;
    let uid = items::uid(&mut tx, &project.id, id).await?;
    let item = items::locked(&mut tx, &project.id, &[uid]).await?.remove(0);
    fresh("item", expected, item.revision)?;
    let changes = json!({"changes": patch, "pinned": item.pinned_spec.is_some()});
    let rewired = patch.contains_key("depends_on");
    let (input, mut next): (ItemInput, Item) = overlaid(&item, patch)?;
    items::valid(&mut tx, &project, &input).await?;
    if input.id != item.id {
        return Err(invalid("item_invalid", "ID는 만든 뒤에 바꾸지 않습니다."));
    }
    if item.repo != next.repo && item.pipeline_revision_id.is_some() {
        return Err(conflict(
            "item_repo_pinned",
            "고정된 작업의 저장소는 바꾸지 않습니다.",
        ));
    }
    items::claim(&mut tx, &mut next, Some(&item)).await?;
    if rewired {
        project.graph_editable(&mut tx).await?;
        items::depend(&mut tx, &item, true, &input.depends_on).await?;
    }
    next.revision += 1;
    items::write(&mut tx, &next).await?;
    record(&mut tx, item.at(), "item_changed", actor, changes).await?;
    items::refresh(&mut tx, &[uid], actor).await?;
    if rewired {
        let mut open = open(&mut tx, uid, true, workspaces).await?;
        open.case.release(|_| false);
        open.save(&mut tx, actor).await?;
    }
    let next = items::locked(&mut tx, &project.id, &[uid]).await?.remove(0);
    tx.commit().await?;
    Ok(next)
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Cancel {
        reason: String,
    },
    Redo {
        stage: String,
        #[serde(default)]
        key: String,
        reason: String,
    },
    Reopen {
        reason: String,
    },
}

impl Action {
    fn reason(&self) -> &str {
        match self {
            Self::Cancel { reason } | Self::Redo { reason, .. } | Self::Reopen { reason } => reason,
        }
    }

    fn apply(&self, open: &mut Open) -> Result<Vec<Uuid>> {
        open.project.editable()?;
        let started = open.item.pipeline_revision_id.is_some();
        match self {
            Self::Cancel { .. } if open.item.status == ItemStatus::Done => {
                return Err(conflict("item_done", "끝난 일감은 취소하지 않습니다."));
            }
            Self::Cancel { .. } => {
                open.item.status = ItemStatus::Cancelled;
                open.item.status_reason = Some(json!({"cancelled": self.reason()}));
                open.case.release(|run| run.agent().is_none());
                return Ok(open.case.halt(true));
            }
            Self::Redo { stage, key, reason } => {
                open.case.redo(stage, key, reason)?;
            }
            Self::Reopen { .. } if open.item.status == ItemStatus::Cancelled => {
                let back = [ItemStatus::Draft, ItemStatus::Running];
                open.item.status = back[usize::from(started)];
            }
            Self::Reopen { .. } => open.case.reopen()?,
        }
        Ok(Vec::new())
    }
}

pub async fn act<'a>(
    pool: impl Acquire<'a, Database = Postgres>,
    workspaces: &Workspaces,
    (project, item): (&str, &str),
    action: &Action,
    actor: &str,
) -> Result<Vec<Uuid>> {
    act_at(pool, workspaces, (project, item), action, actor, None).await
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemVersion {
    control_epoch: i64,
    pipeline_revision: i64,
    revision: i64,
}

pub async fn act_at<'a>(
    pool: impl Acquire<'a, Database = Postgres>,
    workspaces: &Workspaces,
    (project, item): (&str, &str),
    action: &Action,
    actor: &str,
    expected: Option<ItemVersion>,
) -> Result<Vec<Uuid>> {
    if action.reason().trim().is_empty() {
        return Err(invalid("reason_missing", "이유를 적으세요."));
    }
    let mut tx = pool.begin().await?;
    let uid = items::uid(&mut tx, project, item).await?;
    let mut opened = open(&mut tx, uid, false, workspaces).await?;
    opened.project.edit_at(&mut tx).await?;
    if let Some(version) = expected {
        fresh("item", version.revision, opened.item.revision)?;
        fresh(
            "pipeline",
            version.pipeline_revision,
            opened.project.pipeline_revision,
        )?;
        if opened.project.control_epoch != version.control_epoch || opened.project.id != project {
            return Err(conflict(
                "control_epoch_conflict",
                "제어 세대가 바뀌었습니다.",
            ));
        }
        if matches!(action, Action::Reopen { .. })
            && (opened.project.control != Control::Stopped
                || opened.item.status != ItemStatus::Failed)
        {
            return Err(conflict(
                "not_stopped",
                "멈춘 뒤 실패한 작업의 재시도를 준비하세요.",
            ));
        }
    }
    let apply = |open: &mut Open| {
        open.notes.push(("item_action", json!(action)));
        action.apply(open)
    };
    let (cancel, plan) = change_open(&mut tx, &mut opened, actor, apply).await?;
    tx.commit().await?;
    Ok([cancel, plan.cancel].concat())
}

pub async fn repin<'a>(
    pool: impl Acquire<'a, Database = Postgres>,
    workspaces: &Workspaces,
    (project, item): (&str, &str),
    redo: Option<&Action>,
    actor: &str,
    reason: &str,
) -> Result<Plan> {
    repin_with_scope(
        pool,
        workspaces,
        (project, item),
        redo,
        actor,
        reason,
        false,
    )
    .await
}

pub async fn repin_synced(
    conn: &mut PgConnection,
    workspaces: &Workspaces,
    at: (&str, &str),
    redo: Option<&Action>,
    actor: &str,
    reason: &str,
) -> Result<Plan> {
    repin_with_scope(conn, workspaces, at, redo, actor, reason, true).await
}

async fn repin_with_scope<'a>(
    pool: impl Acquire<'a, Database = Postgres>,
    workspaces: &Workspaces,
    (project, item): (&str, &str),
    redo: Option<&Action>,
    actor: &str,
    reason: &str,
    synced: bool,
) -> Result<Plan> {
    let mut tx = pool.begin().await?;
    let project = lock(&mut tx, project).await?;
    project.editable()?;
    if !synced {
        project.graph_editable(&mut tx).await?;
    }
    let uid = items::uid(&mut tx, &project.id, item).await?;
    if synced {
        let working: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM stage_runs WHERE item_uid = $1
                AND executor->>'type' = 'agent' AND state <> 'settled')",
        )
        .bind(uid)
        .fetch_one(&mut *tx)
        .await?;
        if working {
            return Err(conflict(
                "project_session_live",
                "이 일감의 작업이나 리뷰가 끝난 뒤 다시 고정합니다.",
            ));
        }
    }
    if let Some(redo) = redo {
        let mut open = open(&mut tx, uid, true, workspaces).await?;
        open.notes.push(("item_action", json!(redo)));
        redo.apply(&mut open)?;
        open.save(&mut tx, actor).await?;
    }
    let mut item = items::locked(&mut tx, &project.id, &[uid]).await?.remove(0);
    if item.pipeline_revision_id.is_none() {
        return Err(conflict(
            "item_not_started",
            "아직 시작하지 않아 고정한 정의가 없습니다.",
        ));
    }
    let revision = pipelines::get(&mut tx, &project.id, project.pipeline_revision).await?;
    if item
        .pinned_spec
        .as_ref()
        .map(|spec| &spec.input["target_files"])
        != Some(&item.spec.input["target_files"])
    {
        let live: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM stage_runs WHERE item_uid=$1 AND state <> 'settled')",
        )
        .bind(uid)
        .fetch_one(&mut *tx)
        .await?;
        if live {
            return Err(conflict(
                "item_files_pinned",
                "실행 중인 작업의 파일 범위는 바꾸지 않습니다.",
            ));
        }
    }
    item.pipeline_revision_id = Some(revision.id);
    item.pinned_spec = Some(item.spec.clone());
    items::write(&mut tx, &item).await?;
    let mut open = open(&mut tx, uid, true, workspaces).await?;
    let plan = open.replan(super::runs::NO_SEAT);
    open.save(&mut tx, actor).await?;
    let pinned = json!({"revision": project.pipeline_revision, "reason": reason});
    record(&mut tx, item.at(), "item_repinned", actor, pinned).await?;
    tx.commit().await?;
    Ok(plan)
}

pub async fn answer(
    conn: &mut PgConnection,
    workspaces: &Workspaces,
    uid: Uuid,
    (question, choice): (&str, &str),
    actor: &str,
) -> Result<bool> {
    let mut open = open(conn, uid, true, workspaces).await?;
    let asks = |run: &&Run| {
        let ask = run.input.ask.as_ref();
        run.open() && ask.is_some_and(|ask| ask.question == question)
    };
    let Some(id) = open.case.runs.iter().find(asks).map(|run| run.id) else {
        return Ok(false);
    };
    let choose = |open: &mut Open| Ok(open.case.choose(id, choice, None)?);
    Ok(change_open(conn, &mut open, actor, choose).await?.0)
}

type HeldRow = (
    Uuid,
    i64,
    String,
    Option<String>,
    Option<String>,
    Option<Json<Condition>>,
);

pub async fn hold(
    pool: &PgPool,
    workspaces: &Workspaces,
    (project, item): (&str, &str),
    expected: i64,
    mut wanted: Option<Hold>,
    actor: &str,
) -> Result<()> {
    if let Some(hold) = &mut wanted {
        hold.text = hold.text.trim().to_owned();
        if !["blocked", "failed"].contains(&&*hold.reason) {
            let rule = "blocked나 failed만 적습니다. approval은 열린 결정에서 나옵니다.";
            return Err(invalid("waiting_reason_invalid", rule));
        }
        if !(1..=300).contains(&hold.text.chars().count()) {
            return Err(invalid("waiting_text_length", "이유는 1~300자로 적으세요."));
        }
    }
    let asked = wanted
        .take_if(|hold| hold.condition.is_none())
        .map(|hold| hold.text);
    let mut tx = pool.begin().await?;
    lock(&mut tx, project).await?;
    let row: Option<HeldRow> = sqlx::query_as(
        "SELECT uid, revision, board_stage, hold_reason, hold_text, hold_condition FROM project_items
         WHERE project_id = $1 AND id = $2 AND eval IS NULL FOR UPDATE",
    )
    .bind(project)
    .bind(item)
    .fetch_optional(&mut *tx)
    .await?;
    let (uid, revision, stage, reason, text, condition) =
        row.ok_or_else(|| missing("item", item))?;
    let held = reason.zip(text).map(|(reason, text)| Hold {
        reason,
        text,
        condition: condition.map(|by| by.0),
    });
    if held == wanted && asked.is_none() {
        return Ok(());
    }
    if stage == DONE {
        return Err(conflict("item_finished", "끝난 일감에는 적지 않습니다."));
    }
    fresh("item", expected, revision)?;
    if let Some(condition) = wanted.as_ref().and_then(|hold| hold.condition.as_ref()) {
        validate(&mut tx, project, uid, condition).await?;
    }
    if wanted.is_some() || asked.is_some() {
        let running: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM stage_runs WHERE item_uid=$1 AND state <> 'settled')",
        )
        .bind(uid)
        .fetch_one(&mut *tx)
        .await?;
        if running {
            return Err(conflict(
                "item_running",
                "이미 시작한 실행은 먼저 끝내거나 기존 중단 절차를 따르세요.",
            ));
        }
    }
    if let Some(question) = asked {
        ask_person(&mut tx, workspaces, uid, question, actor).await?;
        tx.commit().await?;
        return Err(invalid(
            "waiting_condition_required",
            "풀릴 조건이 없어 적지 않고 사람에게 물었습니다.",
        ));
    }
    let change = json!({"from": held, "to": wanted});
    let condition = wanted
        .as_ref()
        .and_then(|hold| hold.condition.as_ref())
        .map(Json);
    let (reason, text) = wanted
        .as_ref()
        .map(|hold| (&hold.reason, &hold.text))
        .unzip();
    sqlx::query(
        "UPDATE project_items SET hold_reason = $2, hold_text = $3, hold_condition=$4,
           revision = revision + 1 WHERE uid = $1",
    )
    .bind(uid)
    .bind(reason)
    .bind(text)
    .bind(condition)
    .execute(&mut *tx)
    .await?;
    let at = Place {
        project,
        item: Some(uid),
        run: None,
    };
    record(&mut tx, at, "item_waiting", actor, change).await?;
    Ok(tx.commit().await?)
}
