use serde_json::{Map, Value, json};
use sqlx::{Acquire, PgConnection, PgPool, Postgres};
use uuid::Uuid;

use super::board::DONE;
use super::error::Result;
use super::events::record;
use super::hold::{issue_progress, normalize_hold, write_hold};
use super::items::Item;
use super::runs::{Open, ask_person, busy, change_open, close_down, open};
use super::split;
use super::waiting::{reconsider, validate};
use super::{
    Control, Project, Workspaces, conflict, find, fresh, invalid, items, lock, missing, overlaid,
    write_transition,
};
use crate::domain::pipeline::{
    Action, Command, Condition, Hold, ItemInput, ItemStatus, ItemVersion, Outcome, Plan, Run,
    StopMode,
};

impl Command {
    fn check(self, project: &Project) -> Result<String> {
        project.check_version(self.expected_control_epoch, self.expected_pipeline_revision)?;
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
    let revived =
        project.control == Control::Stopped && !super::sessions(&mut tx, id).await?.is_empty();
    if !project.allows_stop(mode, revived) {
        return Err(conflict(
            "already_stopping",
            "이미 멈추는 중이거나 멈췄습니다.",
        ));
    }
    project.control = Control::Stopping;
    project.stop_mode = Some(mode);
    project.control_epoch += 1;
    write_transition(&mut tx, &project).await?;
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
    project.edit_at(&mut tx, false).await?;
    project.control = Control::Running;
    project.stop_mode = None;
    project.control_epoch += 1;
    write_transition(&mut tx, &project).await?;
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
    let uid = items::uid(&mut tx, &project.id, id).await?;
    let item = items::locked(&mut tx, &project.id, &[uid]).await?.remove(0);
    if patch.contains_key("waiting") {
        return Err(invalid(
            "invalid_body",
            "기존 일감의 대기는 item wait에서 바꾸세요.",
        ));
    }
    let rewired = patch.contains_key("depends_on");
    let pinned = item.pipeline_revision_id.is_some();
    project.edit_at(&mut tx, rewired && pinned).await?;
    fresh("item", expected, item.revision)?;
    let changes = json!({"changes": patch, "pinned": item.pinned_spec.is_some()});
    let (input, mut next): (ItemInput, Item) = overlaid(&item, patch)?;
    items::valid(&mut tx, &project, &input).await?;
    if input.id != item.id {
        return Err(invalid("item_invalid", "ID는 만든 뒤에 바꾸지 않습니다."));
    }
    if item.repo != next.repo && pinned {
        return Err(conflict(
            "item_repo_pinned",
            "고정된 작업의 저장소는 바꾸지 않습니다.",
        ));
    }
    items::claim(&mut tx, &mut next, Some(&item)).await?;
    if rewired {
        items::depend(&mut tx, &item, true, &input.depends_on).await?;
    }
    next.revision += 1;
    items::write(&mut tx, &next).await?;
    record(&mut tx, item.at(), "item_changed", actor, changes).await?;
    items::refresh(&mut tx, &[uid], actor).await?;
    if rewired && pinned {
        let mut open = open(&mut tx, uid, true, workspaces).await?;
        open.case.release(|_| false);
        open.save(&mut tx, actor).await?;
    }
    let next = items::locked(&mut tx, &project.id, &[uid]).await?.remove(0);
    tx.commit().await?;
    Ok(next)
}

impl Action {
    fn reason(&self) -> &str {
        match self {
            Self::Cancel { reason }
            | Self::Redo { reason, .. }
            | Self::Reopen { reason }
            | Self::Finish { reason } => reason,
        }
    }

    pub(super) fn apply(&self, open: &mut Open) -> Result<Vec<Uuid>> {
        open.project.editable()?;
        let started = open.item.pipeline_revision_id.is_some();
        match self {
            Self::Cancel { .. } if open.item.status == ItemStatus::Done && !open.item.closed() => {
                return Err(conflict("item_done", "끝난 일감은 취소하지 않습니다."));
            }
            Self::Cancel { .. } | Self::Finish { .. } => {
                if matches!(self, Self::Finish { .. }) {
                    open.item.status = ItemStatus::Done;
                    open.item.status_reason = Some(json!({"closed": self.reason()}));
                    open.item.released_at.get_or_insert(open.case.now);
                } else {
                    open.item.status = ItemStatus::Cancelled;
                    open.item.status_reason = Some(json!({"cancelled": self.reason()}));
                }
                open.case.release(|run| run.agent().is_none());
                return Ok(open.case.halt(true));
            }
            Self::Redo { stage, key, reason } => {
                open.redo(stage, key, reason)?;
            }
            Self::Reopen { .. } if open.item.over() => {
                let back = [ItemStatus::Draft, ItemStatus::Running];
                open.item.status = back[usize::from(started)];
            }
            Self::Reopen { .. } => {
                open.case.reopen()?;
                if open.item.status == ItemStatus::Failed {
                    open.item.status = ItemStatus::Running;
                }
            }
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
    let whole = matches!(action, Action::Cancel { .. });
    let mut opened = open(&mut tx, uid, whole, workspaces).await?;
    opened.project.edit_at(&mut tx, false).await?;
    if let Some(version) = expected {
        let (revision, epoch, pipeline) = version.values();
        fresh("item", revision, opened.item.revision)?;
        opened.project.check_version(Some(epoch), Some(pipeline))?;
        if opened.project.id != project {
            return Err(conflict(
                "item_moved",
                "일감이 다른 프로젝트로 옮겨졌습니다.",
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
    let (mut cancel, plan) = change_open(&mut tx, &mut opened, actor, apply).await?;
    if whole {
        cancel.extend(split::cancel_rest(&mut tx, workspaces, &opened, action, actor).await?);
    }
    if matches!(action, Action::Reopen { .. }) {
        let restored =
            |r: &&Run| r.ended(Outcome::Stopped) && r.revoked_at == Some(opened.case.now);
        if let Some(run) = opened.case.runs.iter().find(restored) {
            let hold = &run.evidence["hold_review"]["hold"];
            if hold.is_object() {
                write_hold(&mut tx, opened.item.at(), json!({"to":hold}), actor).await?;
            }
        }
    }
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
    let mut tx = pool.begin().await?;
    let project = lock(&mut tx, project).await?;
    project.editable()?;
    let uid = items::uid(&mut tx, &project.id, item).await?;
    let mut open = open(&mut tx, uid, true, workspaces).await?;
    let working = |run: &Run| run.open() && run.agent().is_some();
    if open.case.runs.iter().any(working) {
        return Err(conflict(
            "project_session_live",
            "이 일감의 작업이나 리뷰가 끝난 뒤 다시 고정합니다.",
        ));
    }
    if let Some(redo) = redo {
        open.notes.push(("item_action", json!(redo)));
        redo.apply(&mut open)?;
        open.save(&mut tx, actor).await?;
    }
    let item = &open.item;
    if item.pipeline_revision_id.is_none() {
        return Err(conflict(
            "item_not_started",
            "아직 시작하지 않아 고정한 정의가 없습니다.",
        ));
    }
    if open.case.spec.input["target_files"] != item.spec.input["target_files"]
        && open.case.runs.iter().any(Run::open)
    {
        return Err(conflict(
            "item_files_pinned",
            "실행 중인 작업의 파일 범위는 바꾸지 않습니다.",
        ));
    }
    let mut open = open.repinned(&mut tx, workspaces, reason).await?;
    let plan = open.replan(super::runs::NO_SEAT);
    open.save(&mut tx, actor).await?;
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

pub async fn hold(
    pool: &PgPool,
    workspaces: &Workspaces,
    (project, item): (&str, &str),
    expected: i64,
    mut wanted: Option<Hold>,
    actor: &str,
) -> Result<()> {
    if let Some(hold) = &mut wanted {
        normalize_hold(hold)?;
    }
    let asked = wanted
        .take_if(|hold| hold.condition.is_none())
        .map(|hold| hold.text);
    let mut tx = pool.begin().await?;
    lock(&mut tx, project).await?;
    let uid = items::uid(&mut tx, project, item).await?;
    let mut opened = open(&mut tx, uid, true, workspaces).await?;
    let row = &opened.item;
    if row.eval.is_some() {
        return Err(missing("item", item));
    }
    let held = row.hold_reason.as_ref().map(|reason| Hold {
        reason: reason.clone(),
        text: row.hold_text.clone().unwrap_or_default(),
        condition: row.hold_condition.clone(),
    });
    if let Some(Condition::After { pending, .. }) =
        wanted.as_mut().and_then(|h| h.condition.as_mut())
        && let Some(Condition::After { pending: old, .. }) = &row.hold_condition
    {
        *pending = *old;
    }
    if let Some(hold) = &wanted
        && let Some(Condition::IssueClosed { repo, issue_number }) = &hold.condition
        && !issue_progress(&mut tx, repo, *issue_number)
            .await?
            .needs_hold()?
    {
        wanted = None;
    }
    if asked.is_none() && held == wanted {
        return Ok(());
    }
    if row.board_stage == DONE {
        return Err(conflict("item_finished", "끝난 일감에는 적지 않습니다."));
    }
    fresh("item", expected, row.revision)?;
    let mut timed = false;
    if let Some(hold) = wanted.as_mut()
        && let Some(condition) = hold.condition.as_mut()
    {
        if !matches!(condition, Condition::IssueClosed { .. }) {
            validate(&mut tx, project, uid, condition, &hold.text).await?;
        }
        if let Condition::After { pending, .. } = condition {
            *pending = Some(true);
            timed = true;
        }
    }
    if asked.is_none() && held.is_some() {
        let reviews = |r: &&Run| r.open() && r.evidence["hold_review"].is_object();
        if let Some(run) = opened.case.runs.iter().find(reviews) {
            opened
                .case
                .end(run.id, Outcome::Superseded, "보류가 바뀌었습니다.")?;
        }
    }
    if (wanted.is_some() || asked.is_some()) && opened.case.runs.iter().any(Run::open) {
        return Err(conflict(
            "item_running",
            "이미 시작한 실행은 먼저 끝내거나 기존 중단 절차를 따르세요.",
        ));
    }
    if let Some(question) = asked {
        ask_person(&mut tx, workspaces, uid, question, actor).await?;
        tx.commit().await?;
        return Err(invalid(
            "waiting_condition_required",
            "풀릴 조건이 없어 적지 않고 사람에게 물었습니다.",
        ));
    }
    let change = json!({"from":held,"to":wanted});
    write_hold(&mut tx, opened.item.at(), change, actor).await?;
    let row = &mut opened.item;
    row.hold_condition = wanted.and_then(|h| h.condition);
    row.revision += 1;
    if timed {
        if !opened.project.live() || opened.blocked || row.over() || row.status == ItemStatus::Draft
        {
            return Err(conflict(
                "stage_not_ready",
                "준비된 일감에서 시각을 제안하세요.",
            ));
        }
        reconsider(&mut tx, row, &mut opened.case, false).await?;
    }
    opened.save(&mut tx, actor).await?;
    Ok(tx.commit().await?)
}
