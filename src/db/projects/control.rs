use serde_json::json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::events::record;
use super::runs::{Open, change, open};
use super::{
    Control, Project, StopMode, Workspaces, conflict, find, invalid, items, lock, missing,
    pipelines, write,
};
use crate::domain::pipeline::{Executor, ItemStatus, Owner, Plan, Run};
use crate::error::AppResult;

async fn busy(conn: &mut PgConnection, project: &str) -> AppResult<Vec<Uuid>> {
    let rows = sqlx::query_scalar(
        "SELECT uid FROM project_items i WHERE project_id = $1 AND EXISTS (
             SELECT 1 FROM stage_runs r WHERE r.item_uid = i.uid AND r.state <> 'settled')
         ORDER BY uid",
    );
    Ok(rows.bind(project).fetch_all(conn).await?)
}

pub async fn stop(
    pool: &PgPool,
    workspaces: &Workspaces,
    id: &str,
    mode: StopMode,
    actor: &str,
    reason: &str,
) -> AppResult<(Project, Vec<Uuid>)> {
    let mut tx = pool.begin().await?;
    let mut project = lock(&mut tx, id).await?;
    let hurried = (project.stop_mode, mode) == (Some(StopMode::Finish), StopMode::Immediate);
    if project.control != Control::Running && !(hurried && project.control == Control::Stopping) {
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

pub async fn sessions(conn: &mut PgConnection, project: &str) -> AppResult<Vec<String>> {
    let rows = sqlx::query_scalar(
        "SELECT DISTINCT s.session_key FROM project_items i JOIN stage_runs r ON r.item_uid = i.uid
         JOIN sessions s ON r.evidence->>'thread_id' IN (s.thread_channel_id, s.channel_id)
         WHERE i.project_id = $1 AND s.status NOT IN ('disconnected', 'aborted')",
    );
    Ok(rows.bind(project).fetch_all(conn).await?)
}

pub async fn close_down(pool: &PgPool, id: &str) -> AppResult<()> {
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

pub async fn resume(pool: &PgPool, id: &str, actor: &str, reason: &str) -> AppResult<Project> {
    let mut tx = pool.begin().await?;
    let mut project = lock(&mut tx, id).await?;
    if project.control != Control::Stopped {
        return Err(conflict("not_stopped", "멈춘 프로젝트만 다시 시작합니다."));
    }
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
) -> AppResult<Project> {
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
        let kept = |run: &Run| run.stage_id != stage || run.owner == owner;
        open.case
            .release(|run| kept(run) || run.executor == Executor::Decision);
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

    fn apply(&self, open: &mut Open) -> AppResult<Vec<Uuid>> {
        open.project.editable()?;
        let started = open.item.pipeline_revision_id.is_some();
        match self {
            Self::Cancel { .. } if open.item.status == ItemStatus::Done => {
                return Err(conflict("item_done", "끝난 일감은 취소하지 않습니다."));
            }
            Self::Cancel { .. } => {
                open.item.status = ItemStatus::Cancelled;
                open.item.status_reason = Some(json!({"cancelled": self.reason()}));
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

pub async fn act(
    pool: &PgPool,
    workspaces: &Workspaces,
    (project, item): (&str, &str),
    action: &Action,
    actor: &str,
) -> AppResult<Vec<Uuid>> {
    if action.reason().trim().is_empty() {
        return Err(invalid("reason_missing", "이유를 적으세요."));
    }
    let uid = items::uid(&mut *pool.acquire().await?, project, item).await?;
    let apply = |open: &mut Open| {
        open.notes.push(("item_action", json!(action)));
        action.apply(open)
    };
    let (cancel, plan) = change(pool, workspaces, uid, false, actor, apply).await?;
    Ok([cancel, plan.cancel].concat())
}

pub async fn repin(
    pool: &PgPool,
    workspaces: &Workspaces,
    (project, item): (&str, &str),
    actor: &str,
    reason: &str,
) -> AppResult<Plan> {
    let mut tx = pool.begin().await?;
    let project = lock(&mut tx, project).await?;
    project.editable()?;
    let uid = items::uid(&mut tx, &project.id, item).await?;
    let mut item = items::locked(&mut tx, &project.id, &[uid]).await?.remove(0);
    if item.pipeline_revision_id.is_none() {
        return Err(conflict(
            "item_not_started",
            "아직 시작하지 않아 고정한 정의가 없습니다.",
        ));
    }
    let revision = pipelines::get(&mut tx, &project.id, project.pipeline_revision).await?;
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
