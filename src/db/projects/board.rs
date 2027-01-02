use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::error::{Result as ProjectResult, read_unavailable};
use super::phases::{listed, progress};
use super::{Activity, Control, Workspaces, missing, runs};
use crate::db::session_status::{AWAITING_BG, TURN_ACTIVE};
use crate::domain::lifecycle::STALE_TURN_GRACE;
use crate::domain::pipeline::{ItemStatus, Priority, ProjectStatus, StopMode, Use, WAIT_LABELS};

pub const TODO: &str = "$todo";
pub const DONE: &str = "$done";
const OVERDUE_CYCLES: i32 = 3;

type Read<T> = Result<T, sqlx::Error>;
type CardRow = (Json<ProjectCard>, Option<DateTime<Utc>>, Option<String>);

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectIssue"))]
pub struct Issue {
    repo: String,
    number: i64,
    url: String,
    title: Option<String>,
    state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    assignees: Option<Vec<String>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectPerson"))]
pub struct Person {
    id: String,
    name: String,
    color: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectCounts"))]
pub struct Counts {
    total: i64,
    todo: i64,
    active: i64,
    done: i64,
    waiting: i64,
    pending: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectStageCount"))]
pub struct StageCount {
    board_stage: String,
    count: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectBoardStage"))]
pub struct Column {
    id: String,
    name: String,
    #[serde(default)]
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    shared: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectSourceError"))]
pub struct SourceError {
    reason: String,
    message: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectSource"))]
pub struct Source {
    status: String,
    as_of: Option<DateTime<Utc>>,
    error: Option<SourceError>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectSources"))]
pub struct Sources {
    github: Source,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
pub struct ProjectCard {
    pub id: String,
    workspace_id: String,
    name: String,
    status: ProjectStatus,
    control: Control,
    stop_mode: Option<StopMode>,
    control_epoch: i64,
    max_active_items: i32,
    decision_agent: Option<String>,
    owner_channel_id: Option<String>,
    wake_owner: bool,
    paid_cap_usd: Option<f64>,
    private: bool,
    repo: Option<String>,
    umbrella_issue: Option<Issue>,
    owner: Person,
    revision: i64,
    pipeline_revision: i64,
    #[serde(default)]
    counts: Counts,
    #[serde(default)]
    stage_counts: Vec<StageCount>,
    pub created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    #[serde(default)]
    pub sources: Sources,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    goals: Option<Vec<ProjectGoal>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    board: Option<Vec<Column>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    controls: Option<ProjectControls>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
pub struct ProjectControls {
    event_seq: i64,
    sessions: i64,
    unsettled: i64,
    unknown: i64,
    external: i64,
    graph_denied: Option<String>,
    edit_denied: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    waiting_reason: Option<String>,
    can_start: bool,
    can_resume: bool,
    stop_modes: Vec<StopMode>,
    tasks: Vec<ProjectTaskState>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
pub struct ProjectTaskState {
    id: String,
    title: String,
    number: Option<i64>,
    revision: i64,
    status: ItemStatus,
    phases: Vec<ProjectItemPhase>,
    waiting: Option<Waiting>,
    pending: Option<Pending>,
    run_state: Option<String>,
    retryable: bool,
    depends_on: Vec<String>,
    ready_after: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
pub struct ProjectItemPhase {
    stage: Option<String>,
    kind: String,
    round: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectItemWaiting"))]
pub struct Waiting {
    reason: String,
    text: String,
    decision_request_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    condition: Option<serde_json::Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectItemPending"))]
pub struct Pending {
    reason: String,
    stage: Option<String>,
    text: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectItemProgress"))]
pub struct Progress {
    started_at: Option<DateTime<Utc>>,
    last_moved_at: Option<DateTime<Utc>>,
    reason: Option<String>,
    next_check_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectPullRequest"))]
pub struct PullRequest {
    number: i64,
    url: String,
    state: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectItemAgent"))]
pub struct Agent {
    id: String,
    #[serde(default)]
    working: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
pub struct ProjectItemCard {
    id: String,
    project_id: String,
    revision: i64,
    status: ItemStatus,
    title: String,
    priority: Option<Priority>,
    issue: Option<Issue>,
    board_stage: String,
    stage_entered_at: DateTime<Utc>,
    pinned_pipeline_revision: Option<i64>,
    phases: Vec<ProjectItemPhase>,
    waiting: Option<Waiting>,
    pending: Option<Pending>,
    progress: Option<Progress>,
    pull_request: Option<PullRequest>,
    agent: Option<Agent>,
    labels: Vec<String>,
    updated_at: DateTime<Utc>,
}

#[derive(Clone, Copy, Default)]
pub struct ProjectFilter<'a> {
    pub id: Option<&'a str>,
    pub workspace: Option<&'a str>,
    pub status: Option<ProjectStatus>,
}

#[derive(Clone, Copy, Default)]
pub struct ItemFilter<'a> {
    pub id: Option<&'a str>,
    pub board_stage: Option<&'a str>,
    pub waiting: bool,
}

fn source(
    umbrella: bool,
    synced: Option<DateTime<Utc>>,
    failed: Option<String>,
    minutes: u64,
) -> Source {
    let late = TimeDelta::minutes(minutes as i64) * OVERDUE_CYCLES;
    let overdue = synced.is_some_and(|at| minutes > 0 && Utc::now() - at > late);
    let failed = failed.or(overdue.then(|| "github_sync_overdue".to_owned()));
    let failed = failed.or(synced.is_none().then(|| "not_synced_yet".to_owned()));
    let status = match (&failed, synced) {
        _ if !umbrella => "disabled",
        (None, _) => "ok",
        (Some(_), Some(_)) => "stale",
        (Some(_), None) => "unavailable",
    };
    let error = failed.filter(|_| umbrella).map(|reason| {
        if let Some(detail) = reason.strip_prefix("github_sync_failed:") {
            return SourceError {
                reason: "github_sync_failed".to_owned(),
                message: format!("다음 이슈의 완료 기준을 반영하지 못했어요.\n{detail}"),
            };
        }
        let message = match &*reason {
            "github_sync_overdue" => "GitHub 소식을 오랫동안 새로 읽지 못했어요.",
            "not_synced_yet" => "GitHub을 아직 읽지 않았어요.",
            "issue_in_other_project" => "다른 프로젝트에 속한 하위 이슈가 있어요.",
            "github_sync_failed" => "GitHub에서 읽은 내용을 저장하지 못했어요.",
            _ => "GitHub을 읽지 못했어요.",
        };
        SourceError {
            message: message.to_owned(),
            reason,
        }
    });
    Source {
        status: status.to_owned(),
        as_of: synced.filter(|_| status == "stale"),
        error,
    }
}

pub async fn projects(
    conn: &mut PgConnection,
    by: ProjectFilter<'_>,
    before: Option<(DateTime<Utc>, String)>,
    limit: i64,
    sync_minutes: u64,
) -> Read<Vec<ProjectCard>> {
    let (at, last) = before.unzip();
    let rows: Vec<CardRow> = sqlx::query_as(
        "SELECT jsonb_build_object(
                    'id', p.id, 'workspace_id', p.workspace_id, 'name', p.name,
                    'status', p.status, 'control', p.control, 'stop_mode', p.stop_mode,
                    'control_epoch', p.control_epoch,
                    'max_active_items', p.max_active_items, 'decision_agent', p.decision_agent,
                    'owner_channel_id', p.owner_channel_id, 'wake_owner', p.wake_owner,
                    'paid_cap_usd', p.paid_cap_usd, 'private', p.private, 'repo', p.repo,
                    'revision', p.revision, 'pipeline_revision', p.pipeline_revision,
                    'created_at', p.created_at, 'updated_at', p.updated_at,
                    'owner', jsonb_build_object('id', u.id, 'name', u.name, 'color', u.color),
                    'umbrella_issue', CASE WHEN p.umbrella_issue IS NOT NULL AND p.repo IS NOT NULL
                        THEN jsonb_build_object(
                            'repo', p.repo, 'number', p.umbrella_issue, 'title', p.umbrella_title,
                            'url', 'https://github.com/' || p.repo || '/issues/' || p.umbrella_issue,
                            'state', p.umbrella_state) END),
                p.github_synced_at, p.github_error
         FROM projects p JOIN dashboard_users u ON u.id = p.owner_user_id
         WHERE ($1::TEXT IS NULL OR p.id = $1) AND ($2::TEXT IS NULL OR p.workspace_id = $2)
           AND (p.status = $3 OR $3::TEXT IS NULL AND ($1 IS NOT NULL OR p.status <> 'archived'))
           AND ($4::TIMESTAMPTZ IS NULL OR (p.created_at, p.id) < ($4, $5))
         ORDER BY p.created_at DESC, p.id DESC LIMIT $6",
    )
    .bind(by.id)
    .bind(by.workspace)
    .bind(by.status.map(ProjectStatus::label))
    .bind(at)
    .bind(last)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await?;
    let ids: Vec<_> = rows.iter().map(|row| row.0.id.clone()).collect();
    let counted: Vec<(String, String, i64, i64, i64)> = sqlx::query_as(listed!("NULL",
        "SELECT project_id, place, COUNT(*),
             COUNT(*) FILTER (WHERE waiting->>'reason' <> 'agent_question'), COUNT(pending) FROM listed
         WHERE project_id = ANY($1) AND eval IS NULL
         GROUP BY project_id, place ORDER BY place"
    ))
    .bind(ids)
    .fetch_all(conn)
    .await?;
    let mut stages: HashMap<String, Vec<_>> = HashMap::new();
    for (project, board_stage, count, waiting, pending) in counted {
        let mine = stages.entry(project).or_default();
        mine.push((StageCount { board_stage, count }, waiting, pending));
    }
    let cards = rows.into_iter().map(|(Json(mut card), synced, failed)| {
        for (stage, waiting, pending) in stages.remove(&card.id).unwrap_or_default() {
            let counts = &mut card.counts;
            counts.total += stage.count;
            counts.waiting += waiting;
            counts.pending += pending;
            *match &*stage.board_stage {
                TODO => &mut counts.todo,
                DONE => &mut counts.done,
                _ => &mut counts.active,
            } += stage.count - waiting - pending;
            card.stage_counts.push(stage);
        }
        card.sources.github = source(card.umbrella_issue.is_some(), synced, failed, sync_minutes);
        card
    });
    Ok(cards.collect())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
pub struct ProjectGoal {
    id: String,
    text: String,
    op: String,
    value: f64,
    measured: Option<f64>,
    status: String,
    run: Option<Uuid>,
}

async fn goals(conn: &mut PgConnection, id: &str) -> ProjectResult<Option<Vec<ProjectGoal>>> {
    let p = super::find(conn, id).await?;
    if p.goals.is_empty() {
        return Ok(None);
    }
    let rows = p.goal_states(conn).await?;
    let mut goals = Vec::new();
    for row in rows {
        let goal = &row["goal"];
        let phase = row["phase"].as_str().unwrap_or_default();
        let label = match phase {
            "new" if !p.live() => "시작 전",
            "new" | "measuring" => "재는 중",
            "user" => "사용자 답 기다림",
            "met" => "맞음",
            "more" | "ok" => "일감 완료 기다림",
            "closed" => "목표에 못 미침",
            "second" => "다른 회사의 확인 기다림",
            _ => "판단 기다림",
        };
        let mut status = label.to_owned();
        if let Some(reason) = row["error"].as_str() {
            status = format!("재지 못함 · {reason} · {status}");
        }
        if let Some(reason) = row["waiting"]
            .as_str()
            .or_else(|| row["refusal"].as_str())
            .or_else(|| row["cancelled"].as_str())
        {
            status.push_str(&format!(" · {reason}"));
        }
        let field = |key: &str| goal[key].as_str().unwrap_or_default().to_owned();
        goals.push(ProjectGoal {
            id: field("id"),
            text: field("text"),
            op: field("op"),
            value: goal["value"]
                .as_f64()
                .ok_or_else(|| super::invalid("goal_invalid", "목표 숫자가 없어요."))?,
            measured: row["measured"]
                .as_f64()
                .or_else(|| row["previous"].as_f64()),
            status,
            run: row["run"].as_str().and_then(|id| id.parse().ok()),
        });
    }
    Ok(Some(goals))
}

pub async fn project(
    conn: &mut PgConnection,
    id: &str,
    sync_minutes: u64,
) -> ProjectResult<ProjectCard> {
    let by = ProjectFilter {
        id: Some(id),
        ..ProjectFilter::default()
    };
    let mut card = projects(conn, by, None, 1, sync_minutes)
        .await?
        .pop()
        .ok_or_else(|| missing("project", id))?;
    type Shared = Option<Json<Vec<Use>>>;
    let (description, Json(stages), uses): (String, Json<Vec<Column>>, Shared) = sqlx::query_as(
        "SELECT p.description, r.definition->'stages', r.uses FROM projects p
         JOIN project_pipeline_revisions r ON r.project_id = p.id AND r.revision = p.pipeline_revision
         WHERE p.id = $1",
    )
    .bind(id)
    .fetch_one(&mut *conn)
    .await?;
    card.goals = goals(conn, id).await?;
    card.controls = Some(controls(conn, id).await?);
    let column = |id: &str, name: &str, kind: &str| Column {
        id: id.to_owned(),
        name: name.to_owned(),
        kind: kind.to_owned(),
        shared: None,
    };
    let uses = uses.map_or_else(Vec::new, |uses| uses.0);
    let active = |by: &Column| {
        let mut uses = uses.iter();
        let from = uses.find(|shared| shared.ids().any(|id| id == by.id));
        Column {
            shared: from.map(|shared| shared.name.clone()),
            ..column(&by.id, &by.name, "active")
        }
    };
    let mut board = vec![column(TODO, "시작 전", "todo")];
    board.extend(stages.iter().map(active));
    board.push(column(DONE, "끝남", "done"));
    for StageCount { board_stage, .. } in &card.stage_counts {
        if !board.iter().any(|by| by.id == *board_stage) {
            board.insert(board.len() - 1, column(board_stage, board_stage, "active"));
        }
    }
    (card.description, card.board) = (Some(description), Some(board));
    Ok(card)
}

pub async fn status(conn: &mut PgConnection, name: &str) -> ProjectResult<Value> {
    let found: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, name FROM projects WHERE id = $1 OR name = $1
         ORDER BY (id = $1) DESC, id LIMIT 2",
    )
    .bind(name)
    .fetch_all(&mut *conn)
    .await
    .map_err(read_unavailable)?;
    let (id, title) = found.first().ok_or_else(|| missing("project", name))?;
    if id != name && found.len() > 1 {
        return Err(super::conflict(
            "project_name_ambiguous",
            "프로젝트 ID로 다시 조회하세요.",
        ));
    }
    let mut project = json!({"id":id,"name":title});
    if let Some(goals) = goals(conn, id).await? {
        project["goals"] = json!(goals);
    }
    let items: Vec<Value> = sqlx::query_scalar(listed!("$2",
        concat!("SELECT jsonb_build_object(
            'id', i.id, 'title', i.title, 'stage', i.place, 'status', i.status,
            'stage_entered_at', i.since,
            'elapsed_seconds', GREATEST(0, floor(EXTRACT(EPOCH FROM CASE
                WHEN i.status IN ('done','failed','cancelled') THEN i.since - added.created_at
                ELSE NOW() - i.since END))::BIGINT),
            'progress', work.progress,
            'blocked_reason', COALESCE(i.waiting->>'text', i.pending->>'text'),
            'decision_request_id', decision.request_id, 'decision_url', CASE
                WHEN i.pending->>'reason'='user_reply' AND decision.request_id IS NULL THEN i.choice_url
                ELSE decision.url END)
         FROM listed i LEFT JOIN (
             SELECT item_uid, min(created_at) AS created_at
             FROM project_events WHERE kind = 'item_created' GROUP BY item_uid
         ) added ON added.item_uid = i.uid
         ", progress!(), "
         LEFT JOIN LATERAL (
             SELECT d.request_id, CASE WHEN f.guild_id ~ '^[0-9]+$'
                AND p.forum_thread_id ~ '^[0-9]+$' AND p.forum_message_id ~ '^[0-9]+$'
                THEN 'https://discord.com/channels/' || f.guild_id || '/' ||
                     p.forum_thread_id || '/' || p.forum_message_id END AS url
             FROM decision_requests d JOIN stage_runs r ON r.id=d.stage_run_id
             JOIN project_items origin ON origin.uid=r.item_uid
             LEFT JOIN decision_publication_status p ON p.request_id=d.request_id AND p.state='disabled'
             LEFT JOIN decision_forums f ON f.forum_id=p.forum_id AND f.state='ready'
             WHERE origin.project_id=i.project_id AND d.scope <> 'dm' AND d.forum_deleted_at IS NULL
               AND r.revoked_at IS NULL
               AND (d.request_id::text=i.waiting->>'decision_request_id' AND origin.uid=i.uid
                    OR i.waiting->'condition'->>'kind'='decision'
                       AND d.request_id::text=i.waiting->'condition'->>'request_id'
                       AND origin.uid<>i.uid AND EXISTS (SELECT 1 FROM decision_options o
                           WHERE o.request_id=d.request_id
                             AND o.option_key=i.waiting->'condition'->>'option'))
               AND (d.closed_at IS NULL AND r.state <> 'settled'
                    AND NOT EXISTS (SELECT 1 FROM decision_input_events e
                                    WHERE e.request_id=d.request_id AND e.kind='selection')
                    OR i.waiting->'condition'->>'owner_device'='true'
                       AND d.request_id::text=i.waiting->'condition'->>'request_id'
                       AND (r.state <> 'settled' OR (r.outcome IN ('granted','passed','failed','stopped')
                            AND r.verdict->>'choice'=i.waiting->'condition'->>'option'))
                       AND EXISTS (SELECT 1 FROM decision_input_events e JOIN decision_options o USING(request_id)
                           WHERE e.request_id=d.request_id AND e.kind='selection'
                             AND e.requester_agent_id=d.requester_agent_id AND e.logical_channel_id=d.target_channel_id
                             AND o.option_key=i.waiting->'condition'->>'option'
                             AND o.ordinal=ANY(e.option_ordinals)))
             ORDER BY d.created_at, d.request_id LIMIT 1) decision ON true
         WHERE i.project_id=$1 AND i.eval IS NULL ORDER BY i.id"
    )))
    .bind(id)
    .bind(&*WAIT_LABELS)
    .fetch_all(conn)
    .await
    .map_err(read_unavailable)?;
    Ok(json!({"project":project,"items":items}))
}

async fn stopping_reason(
    conn: &mut PgConnection,
    project: &super::Project,
    sessions: i64,
) -> ProjectResult<Option<String>> {
    if project.control != Control::Stopping {
        return Ok(None);
    }
    let why = sqlx::query_scalar::<_, Option<String>>(concat!(
        "SELECT COALESCE((SELECT ", super::phases::stop_line!(), "
             FROM project_items i JOIN stage_runs r ON r.item_uid=i.uid
             JOIN project_pipeline_revisions v ON v.id=r.pipeline_revision_id
             CROSS JOIN LATERAL (SELECT COALESCE((SELECT s->>'name' FROM jsonb_array_elements(v.definition->'stages') s
                 WHERE s->>'id'=r.stage_id),r.stage_id) AS name) stage
             LEFT JOIN worker_nodes node ON node.instance_id=COALESCE(r.node_id,r.evidence->>'waiting_node')
             WHERE i.project_id=$1 AND r.state<>'settled'
             ORDER BY COALESCE(r.evidence->'node_offline'='true',false) DESC, (r.state='unknown') DESC,
                 r.reserved_at,r.id LIMIT 1),
             CASE WHEN $2::bigint>0 THEN '세션이 끝났는지 확인하지 못했어요' END)
         WHERE ", super::phases::overdue_stop!("$1")
    ))
    .bind(&project.id)
    .bind(sessions)
    .fetch_optional(conn)
    .await?;
    Ok(why.flatten())
}

async fn controls(conn: &mut PgConnection, id: &str) -> super::error::Result<ProjectControls> {
    let project = super::find(conn, id).await?;
    let activity = Activity::read(conn, id).await?;
    let waiting_reason = stopping_reason(conn, &project, activity.sessions).await?;
    let quiet = activity.quiet().is_ok();
    let can_resume = project.control == Control::Stopped && quiet;
    let event_seq =
        sqlx::query_scalar("SELECT COALESCE(MAX(seq),0) FROM project_events WHERE project_id=$1")
            .bind(id)
            .fetch_one(&mut *conn)
            .await?;
    let rows: Vec<Json<ProjectTaskState>> = sqlx::query_scalar(listed!("$3",
        "SELECT jsonb_build_object('id', i.id, 'title', i.title, 'number', i.issue_number,
            'revision', i.revision, 'status', i.status, 'run_state', r.state,
            'phases', i.phases, 'waiting', i.waiting, 'pending', i.pending,
            'retryable', $2::boolean AND i.status='failed' AND EXISTS (
                SELECT 1 FROM stage_runs s WHERE s.item_uid=i.uid AND s.outcome='stopped' AND s.revoked_at IS NULL),
            'depends_on', COALESCE(d.needs, '{}'),
            'ready_after', CASE WHEN i.status='waiting' AND cardinality(d.unmet)=1
                AND (i.hold_condition IS NULL OR i.hold_condition->>'kind'='item_released'
                     AND i.hold_condition->>'uid'=d.uids[1])
                AND i.waiting->>'decision_request_id' IS NULL THEN d.unmet[1] END)
         FROM listed i LEFT JOIN LATERAL (
             SELECT array_agg(p.id ORDER BY p.id) AS needs,
                    array_agg(p.id) FILTER (WHERE p.released_at IS NULL) AS unmet,
                    array_agg(p.uid::text) FILTER (WHERE p.released_at IS NULL) AS uids
             FROM project_item_deps e JOIN project_items p ON p.uid=e.depends_on_uid
             WHERE e.item_uid=i.uid) d ON true
         LEFT JOIN LATERAL (SELECT state FROM stage_runs WHERE item_uid=i.uid AND state <> 'settled'
             ORDER BY state='unknown' DESC, state='started' DESC, reserved_at LIMIT 1) r ON true
         WHERE i.project_id=$1 AND i.eval IS NULL ORDER BY i.id"
    )).bind(id).bind(can_resume).bind(&*WAIT_LABELS).fetch_all(conn).await?;
    let denied = |check: super::error::Result<()>| {
        check
            .err()
            .map(|e| e.context["reason"].as_str().unwrap_or_default().to_owned())
    };
    Ok(ProjectControls {
        event_seq,
        sessions: activity.sessions,
        unsettled: activity.unsettled,
        unknown: activity.unknown,
        external: activity.external,
        graph_denied: denied(activity.edit(&project, true)),
        edit_denied: denied(activity.edit(&project, false)),
        waiting_reason,
        can_start: project.status == ProjectStatus::Planned
            && project.control == Control::Running
            && quiet,
        can_resume,
        stop_modes: [StopMode::Immediate, StopMode::Finish]
            .into_iter()
            .filter(|_| project.status == ProjectStatus::Active)
            .filter(|mode| project.allows_stop(*mode, activity.sessions > 0))
            .collect(),
        tasks: rows.into_iter().map(|row| row.0).collect(),
    })
}

async fn sources(
    conn: &mut PgConnection,
    project: &str,
    sync_minutes: u64,
) -> Read<Option<Sources>> {
    let row: Option<(bool, Option<DateTime<Utc>>, Option<String>)> = sqlx::query_as(
        "SELECT umbrella_issue IS NOT NULL, github_synced_at, github_error
         FROM projects WHERE id = $1",
    )
    .bind(project)
    .fetch_optional(conn)
    .await?;
    Ok(row.map(|(umbrella, synced, failed)| Sources {
        github: source(umbrella, synced, failed, sync_minutes),
    }))
}

pub async fn items(
    conn: &mut PgConnection,
    project: &str,
    by: ItemFilter<'_>,
    before: Option<i64>,
    limit: i64,
) -> Read<Vec<(i64, ProjectItemCard)>> {
    let rows: Vec<(i64, Json<ProjectItemCard>)> = sqlx::query_as(listed!("$7",
        concat!("SELECT i.item_seq, jsonb_build_object(
                    'id', i.id, 'project_id', i.project_id, 'revision', i.revision,
                    'status', i.status, 'title', i.title, 'priority', i.priority, 'board_stage', i.place,
                    'stage_entered_at', i.since, 'phases', i.phases, 'waiting', i.waiting, 'pending', i.pending,
                    'progress', work.progress, 'labels', i.labels, 'updated_at', i.updated_at,
                    'pinned_pipeline_revision', v.revision,
                    'agent', CASE WHEN g.id IS NOT NULL THEN jsonb_build_object('id', g.id) END,
                    'pull_request', CASE WHEN i.pr_state IS NOT NULL THEN jsonb_build_object(
                        'number', i.pr_number, 'url', i.pr_url, 'state', i.pr_state) END,
                    'issue', CASE WHEN i.issue_number IS NOT NULL AND i.repo IS NOT NULL
                        THEN jsonb_build_object(
                            'repo', i.repo, 'number', i.issue_number, 'title', i.issue_title,
                            'url', 'https://github.com/' || i.repo || '/issues/' || i.issue_number,
                            'state', i.issue_state, 'assignees', i.assignees) END)
         FROM listed i ", progress!(), "
         LEFT JOIN project_pipeline_revisions v ON v.id = i.pipeline_revision_id
         LEFT JOIN LATERAL (
             SELECT a.id FROM (
                 SELECT 0 AS place, r.executor->>'agent' AS id, r.reserved_at::TEXT AS at
                 FROM stage_runs r WHERE r.item_uid = i.uid AND r.state <> 'settled'
                 UNION ALL
                 SELECT 1, substr(label, 7), label FROM unnest(i.labels) label
                 WHERE label LIKE 'agent:%') named
             JOIN agents a USING (id) ORDER BY named.place, named.at LIMIT 1) g ON true
         WHERE i.project_id = $1 AND CASE WHEN $2::TEXT IS NULL THEN i.eval IS NULL ELSE i.id = $2 END
           AND ($3::TEXT IS NULL OR i.place = $3) AND (NOT $4 OR i.waiting IS NOT NULL)
           AND ($5::BIGINT IS NULL OR i.item_seq < $5)
         ORDER BY i.item_seq DESC LIMIT $6"
    )))
    .bind(project)
    .bind(by.id)
    .bind(by.board_stage)
    .bind(by.waiting)
    .bind(before)
    .bind(limit)
    .bind(&*WAIT_LABELS)
    .fetch_all(&mut *conn)
    .await?;
    let mut cards: Vec<_> = rows
        .into_iter()
        .map(|(seq, Json(card))| (seq, card))
        .collect();
    mark_working(conn, &mut cards).await?;
    Ok(cards)
}

pub async fn item_page(
    conn: &mut PgConnection,
    project: &str,
    board_stage: Option<&str>,
    waiting: bool,
    before: Option<i64>,
    limit: i64,
    sync_minutes: u64,
) -> ProjectResult<(Vec<(i64, ProjectItemCard)>, Sources)> {
    let sources = sources(conn, project, sync_minutes)
        .await
        .map_err(read_unavailable)?
        .ok_or_else(|| missing("project", project))?;
    let by = ItemFilter {
        id: None,
        board_stage,
        waiting,
    };
    let rows = items(conn, project, by, before, limit)
        .await
        .map_err(read_unavailable)?;
    Ok((rows, sources))
}

pub async fn item_detail(
    conn: &mut PgConnection,
    project: &str,
    item: &str,
    workspaces: &Workspaces,
) -> ProjectResult<Value> {
    let mut view = json!(
        runs::views(conn, project, Some(item), workspaces)
            .await?
            .remove(0)
    );
    let by = ItemFilter {
        id: Some(item),
        ..ItemFilter::default()
    };
    let (_, card) = items(conn, project, by, None, 1)
        .await
        .map_err(read_unavailable)?
        .pop()
        .ok_or_else(|| missing("item", item))?;
    if let (Value::Object(view), Value::Object(card)) = (&mut view, json!(card)) {
        view.extend(card);
    }
    if view["input"].get("lane").is_some() {
        view["lane_questions"] = sqlx::query_scalar::<_, Value>(
            "SELECT COALESCE(jsonb_agg(payload || jsonb_build_object('run',run_id) ORDER BY seq),'[]')
             FROM project_events WHERE project_id=$1 AND item_uid=$2::text::uuid AND kind='lane_question'"
        ).bind(project).bind(view["uid"].as_str())
            .fetch_one(conn).await?;
    }
    Ok(view)
}

async fn mark_working(conn: &mut PgConnection, cards: &mut [(i64, ProjectItemCard)]) -> Read<()> {
    let agents: Vec<_> = cards
        .iter_mut()
        .filter(|(_, card)| !matches!(card.board_stage.as_str(), TODO | DONE))
        .filter_map(|(_, card)| card.agent.as_mut())
        .collect();
    if agents.is_empty() {
        return Ok(());
    }
    let mut ids: Vec<_> = agents.iter().map(|agent| agent.id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    let working: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT agent_id FROM sessions
         WHERE closed_at IS NULL AND agent_id = ANY($1) AND status IN ($2, $3)
           AND last_heartbeat > NOW() - make_interval(secs => $4)",
    )
    .bind(ids)
    .bind(TURN_ACTIVE)
    .bind(AWAITING_BG)
    .bind(STALE_TURN_GRACE.as_secs_f64())
    .fetch_all(conn)
    .await?;
    let working: BTreeSet<_> = working.into_iter().collect();
    for agent in agents {
        agent.working = working.contains(&agent.id);
    }
    Ok(())
}

pub async fn workspace_counts(pool: &PgPool) -> Read<BTreeMap<String, i64>> {
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT workspace_id, COUNT(*) FILTER (WHERE status <> 'archived') FROM projects GROUP BY 1",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().collect())
}
