use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use super::{Activity, Control, Project, ProjectStatus, StopMode, Workspaces};
use crate::db::agents::AgentChannelBindings;
use crate::db::session_status::{AWAITING_BG, TURN_ACTIVE};
use crate::domain::lifecycle::STALE_TURN_GRACE;
use crate::domain::pipeline::{Ask, ItemStatus, Owner};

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
    stage_owners: BTreeMap<String, Owner>,
    max_active_items: i32,
    decision_agent: Option<String>,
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
    revision: i64,
    status: ItemStatus,
    waiting: Option<String>,
    run_state: Option<String>,
    retryable: bool,
    depends_on: Vec<String>,
    ready_after: Option<String>,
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
    issue: Option<Issue>,
    board_stage: String,
    stage_entered_at: DateTime<Utc>,
    pinned_pipeline_revision: Option<i64>,
    waiting: Option<Waiting>,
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

async fn questions(conn: &mut PgConnection, ids: &[&str], workspaces: &Workspaces) -> Read<Value> {
    let rows = sqlx::query(
        "SELECT to_jsonb(p) AS project, r.item_uid, r.kind='limit' AS structured,
                r.input#>>'{ask,question}' AS topic, r.evidence->'limit_review' AS review,
                a.provider, a.provider_channels, a.discord_channel_id, a.discord_channel_alt,
                a.discord_channel_cc, a.discord_channel_cdx
         FROM stage_runs r JOIN project_items i ON i.uid=r.item_uid
         JOIN projects p ON p.id=i.project_id
         JOIN agents a ON a.id=r.evidence#>>'{limit_review,recipient,0}'
         WHERE i.project_id=ANY($1) AND r.state <> 'settled' AND r.revoked_at IS NULL
           AND r.evidence#>'{limit_review,sent}'='true'::jsonb
           AND r.evidence#>>'{limit_review,escalation}' IS NULL
         ORDER BY r.reserved_at, r.id",
    )
    .bind(ids)
    .fetch_all(conn)
    .await?;
    let mut waiting: HashMap<Uuid, String> = HashMap::new();
    for row in rows {
        let Json(project): Json<Project> = row.try_get("project")?;
        let review: Value = row.try_get("review")?;
        let who = project.asker(workspaces);
        let agent = AgentChannelBindings::from_row(&row)?;
        let Some(provider) = agent.resolved_primary_provider_kind() else {
            continue;
        };
        let channel = agent
            .primary_channel()
            .as_deref()
            .and_then(crate::config::channel_snowflake);
        if channel.is_none() || review["recipient"] != json!([who, provider.as_str(), channel]) {
            continue;
        }
        let topic = Ask::public_text(row.try_get("topic")?, row.try_get("structured")?);
        let sent = review["sent_at"].as_str().unwrap_or("미기록");
        let text = waiting.entry(row.try_get("item_uid")?).or_default();
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&format!(
            "담당 에이전트: {who}\n질문: {topic}\n물은 시각: {sent}"
        ));
    }
    Ok(json!(waiting))
}

macro_rules! listed {
    ($questions:literal, $rest:expr) => {
        concat!(
            "WITH approvals AS (
                 SELECT DISTINCT ON (r.item_uid) r.item_uid, d.request_id, d.title
                 FROM decision_requests d JOIN stage_runs r ON r.id = d.stage_run_id
                 WHERE d.closed_at IS NULL AND r.state <> 'settled'
                   AND NOT EXISTS (SELECT 1 FROM decision_input_events s
                                   WHERE s.request_id = d.request_id AND s.kind = 'selection')
                 ORDER BY r.item_uid, d.created_at, d.request_id),
             listed AS (
                 SELECT i.*, CASE
                     WHEN i.board_stage = '$done' THEN NULL
                     WHEN a.request_id IS NOT NULL THEN jsonb_build_object(
                         'reason', 'approval', 'text', concat_ws(E'\n\n', a.title, q.text),
                         'decision_request_id', a.request_id)
                     WHEN i.hold_reason IS NOT NULL THEN jsonb_build_object(
                         'reason', i.hold_reason, 'text', concat_ws(E'\n\n', i.hold_text, q.text),
                         'condition', i.hold_condition)
                     WHEN q.text IS NOT NULL THEN jsonb_build_object(
                         'reason', 'agent_question', 'text', q.text) END AS waiting
                 FROM project_items i LEFT JOIN approvals a ON a.item_uid = i.uid
                 CROSS JOIN LATERAL (SELECT ", $questions, "::jsonb->>i.uid::text AS text) q) ",
            $rest
        )
    };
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
                message: format!("다음 이슈의 완료 기준을 반영하지 못했습니다.\n{detail}"),
            };
        }
        let message = match &*reason {
            "github_sync_overdue" => "GitHub 동기화가 오래 돌지 않았습니다.",
            "not_synced_yet" => "GitHub을 아직 읽지 않았습니다.",
            "issue_in_other_project" => "다른 프로젝트에 속한 서브이슈가 있습니다.",
            "github_sync_failed" => "GitHub에서 읽은 내용을 저장하지 못했습니다.",
            _ => "GitHub을 읽지 못했습니다.",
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
    config: &crate::config::Config,
) -> Read<Vec<ProjectCard>> {
    let (at, last) = before.unzip();
    let rows: Vec<CardRow> = sqlx::query_as(
        "SELECT jsonb_build_object(
                    'id', p.id, 'workspace_id', p.workspace_id, 'name', p.name,
                    'status', p.status, 'control', p.control, 'stop_mode', p.stop_mode,
                    'control_epoch', p.control_epoch, 'stage_owners', p.stage_owners,
                    'max_active_items', p.max_active_items, 'decision_agent', p.decision_agent,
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
    let ids: Vec<_> = rows.iter().map(|row| row.0.id.as_str()).collect();
    let pending = questions(conn, &ids, &config.workspaces).await?;
    let counted: Vec<(String, String, i64, i64)> = sqlx::query_as(listed!(
        "$2",
        "SELECT project_id, board_stage, COUNT(*), COUNT(waiting) FROM listed
         WHERE project_id = ANY($1) AND eval IS NULL
         GROUP BY project_id, board_stage ORDER BY board_stage"
    ))
    .bind(ids)
    .bind(pending)
    .fetch_all(conn)
    .await?;
    let mut stages: HashMap<String, Vec<_>> = HashMap::new();
    for (project, board_stage, count, waiting) in counted {
        let mine = stages.entry(project).or_default();
        mine.push((StageCount { board_stage, count }, waiting));
    }
    let cards = rows.into_iter().map(|(Json(mut card), synced, failed)| {
        for (stage, waiting) in stages.remove(&card.id).unwrap_or_default() {
            let counts = &mut card.counts;
            counts.total += stage.count;
            counts.waiting += waiting;
            *match &*stage.board_stage {
                TODO => &mut counts.todo,
                DONE => &mut counts.done,
                _ => &mut counts.active,
            } += stage.count;
            card.stage_counts.push(stage);
        }
        card.sources.github = source(
            card.umbrella_issue.is_some(),
            synced,
            failed,
            config.github.sync_interval_minutes,
        );
        card
    });
    Ok(cards.collect())
}

pub async fn project(
    conn: &mut PgConnection,
    id: &str,
    config: &crate::config::Config,
) -> super::error::Result<Option<ProjectCard>> {
    let by = ProjectFilter {
        id: Some(id),
        ..ProjectFilter::default()
    };
    let Some(mut card) = projects(conn, by, None, 1, config).await?.pop() else {
        return Ok(None);
    };
    let (description, Json(stages)): (String, Json<Vec<Column>>) = sqlx::query_as(
        "SELECT p.description, r.definition->'stages' FROM projects p
         JOIN project_pipeline_revisions r ON r.project_id = p.id AND r.revision = p.pipeline_revision
         WHERE p.id = $1",
    )
    .bind(id)
    .fetch_one(&mut *conn)
    .await?;
    card.controls = Some(controls(conn, id, &config.workspaces).await?);
    let column = |id: &str, name: &str, kind: &str| Column {
        id: id.to_owned(),
        name: name.to_owned(),
        kind: kind.to_owned(),
    };
    let mut board = vec![column(TODO, "시작 전", "todo")];
    board.extend(stages.iter().map(|by| column(&by.id, &by.name, "active")));
    board.push(column(DONE, "끝남", "done"));
    for StageCount { board_stage, .. } in &card.stage_counts {
        if !board.iter().any(|by| by.id == *board_stage) {
            board.insert(board.len() - 1, column(board_stage, board_stage, "active"));
        }
    }
    (card.description, card.board) = (Some(description), Some(board));
    Ok(Some(card))
}

async fn controls(
    conn: &mut PgConnection,
    id: &str,
    workspaces: &Workspaces,
) -> super::error::Result<ProjectControls> {
    let project = super::find(conn, id).await?;
    let activity = Activity::read(conn, id).await?;
    let quiet = activity.quiet().is_ok();
    let can_resume = project.control == Control::Stopped && quiet;
    let event_seq =
        sqlx::query_scalar("SELECT COALESCE(MAX(seq),0) FROM project_events WHERE project_id=$1")
            .bind(id)
            .fetch_one(&mut *conn)
            .await?;
    let pending = questions(conn, &[id], workspaces).await?;
    let rows: Vec<Json<ProjectTaskState>> = sqlx::query_scalar(listed!("$3",
        "SELECT jsonb_build_object('id', i.id, 'title', i.title, 'revision', i.revision,
            'status', i.status, 'run_state', r.state,
            'waiting', COALESCE(i.waiting->>'text', i.status_reason->'waiting'->0->>'reason',
                                array_to_string(d.unmet, ', ')),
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
    )).bind(id).bind(can_resume).bind(pending).fetch_all(conn).await?;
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

pub async fn sources(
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
    workspaces: &Workspaces,
    by: ItemFilter<'_>,
    before: Option<i64>,
    limit: i64,
) -> Read<Vec<(i64, ProjectItemCard)>> {
    let pending = questions(conn, &[project], workspaces).await?;
    let rows: Vec<(i64, Json<ProjectItemCard>)> = sqlx::query_as(listed!("$7",
        "SELECT i.item_seq, jsonb_build_object(
                    'id', i.id, 'project_id', i.project_id, 'revision', i.revision,
                    'status', i.status, 'title', i.title, 'board_stage', i.board_stage,
                    'stage_entered_at', i.stage_entered_at, 'waiting', i.waiting,
                    'labels', i.labels, 'updated_at', i.updated_at,
                    'pinned_pipeline_revision', v.revision,
                    'agent', CASE WHEN g.id IS NOT NULL THEN jsonb_build_object('id', g.id) END,
                    'pull_request', CASE WHEN i.pr_state IS NOT NULL THEN jsonb_build_object(
                        'number', i.pr_number, 'url', i.pr_url, 'state', i.pr_state) END,
                    'issue', CASE WHEN i.issue_number IS NOT NULL AND i.repo IS NOT NULL
                        THEN jsonb_build_object(
                            'repo', i.repo, 'number', i.issue_number, 'title', i.issue_title,
                            'url', 'https://github.com/' || i.repo || '/issues/' || i.issue_number,
                            'state', i.issue_state, 'assignees', i.assignees) END)
         FROM listed i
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
           AND ($3::TEXT IS NULL OR i.board_stage = $3) AND (NOT $4 OR i.waiting IS NOT NULL)
           AND ($5::BIGINT IS NULL OR i.item_seq < $5)
         ORDER BY i.item_seq DESC LIMIT $6"
    ))
    .bind(project)
    .bind(by.id)
    .bind(by.board_stage)
    .bind(by.waiting)
    .bind(before)
    .bind(limit)
    .bind(pending)
    .fetch_all(&mut *conn)
    .await?;
    let mut cards: Vec<_> = rows
        .into_iter()
        .map(|(seq, Json(card))| (seq, card))
        .collect();
    mark_working(conn, &mut cards).await?;
    Ok(cards)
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
