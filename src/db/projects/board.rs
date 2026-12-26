use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::{Activity, Control, ProjectStatus, StopMode};
use crate::db::session_status::{AWAITING_BG, TURN_ACTIVE};
use crate::domain::lifecycle::STALE_TURN_GRACE;
use crate::domain::pipeline::{ItemStatus, Owner};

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
    phases: Vec<ProjectItemPhase>,
    waiting: Option<Waiting>,
    pending: Option<Pending>,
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

macro_rules! listed {
    ($rest:expr) => {
        concat!(
            "WITH approvals AS (
                 SELECT DISTINCT ON (r.item_uid) r.item_uid, d.request_id, d.created_at, r.stage_id,
                     COALESCE(r.input->'ask'->>'question', d.title) AS text
                 FROM decision_requests d JOIN stage_runs r ON r.id = d.stage_run_id
                 WHERE d.closed_at IS NULL AND r.state <> 'settled'
                   AND NOT EXISTS (SELECT 1 FROM decision_input_events s
                                   WHERE s.request_id = d.request_id AND s.kind = 'selection')
                 ORDER BY r.item_uid, d.created_at, d.request_id),
             placed AS (
                 SELECT i.*, w.waiting,
                     CASE WHEN i.status = 'failed' THEN COALESCE(f.stage_id, '$todo')
                          WHEN i.status IN ('running','needs_decision')
                              THEN COALESCE(NULLIF(a.stage_id, '$budget'), run.stage_id,
                                  CASE WHEN c.reason = 'coord' THEN c.stage END, i.board_stage)
                          ELSE i.board_stage END AS place,
                     GREATEST(i.stage_entered_at, a.created_at,
                         CASE WHEN i.status IN ('running','needs_decision') AND i.board_stage <> run.stage_id
                              THEN run.since END) AS since,
                     run.phases AS active, c.stage AS pending_stage,
                     CASE
                         WHEN i.status IN ('draft','done','cancelled','failed') THEN i.status
                         WHEN a.request_id IS NOT NULL THEN 'approval'
                         WHEN i.hold_reason IS NOT NULL THEN CASE i.hold_condition->>'kind'
                             WHEN 'item_released' THEN 'needs' WHEN 'deployment' THEN 'deploy'
                             WHEN 'decision' THEN 'approval' ELSE 'hold' END
                         WHEN w.waiting->>'reason' = 'agent_question' THEN 'review'
                         WHEN c.reason IN ('lane_full','agent_runs_full') THEN 'seat'
                         ELSE c.reason
                     END AS pause,
                     CASE WHEN c.reason IS NOT NULL THEN jsonb_build_object(
                         'reason', c.reason, 'stage', c.stage, 'text', CASE c.reason
                             WHEN 'result' THEN CASE run.tool WHEN 'ci_status' THEN '시험' ELSE COALESCE((
                                 SELECT s->>'name' FROM project_pipeline_revisions v,
                                     jsonb_array_elements(v.definition->'stages') s
                                 WHERE v.id = i.pipeline_revision_id AND s->>'id' = c.stage), '이 단계') END
                                 || ' 결과를 기다려요'
                             WHEN 'deploy' THEN '배포를 기다려요'
                             WHEN 'needs' THEN '앞선 일감을 기다려요' || COALESCE(' · ' || needs.names, '')
                             WHEN 'planned' THEN '프로젝트를 켜면 시작해요'
                             WHEN 'stopped' THEN '프로젝트를 다시 켜면 이어서 해요'
                             WHEN 'coord' THEN '코디의 확인을 기다려요'
                             WHEN 'review' THEN '담당 에이전트의 판단을 기다려요'
                             WHEN 'file_conflict' THEN '같은 파일을 고치는 일감이 끝나기를 기다려요'
                             WHEN 'judging' THEN '다른 판정이 끝나기를 기다려요'
                             WHEN 'retry_after' THEN '오류가 나서 잠시 뒤 다시 해요'
                             WHEN 'provider_limited' THEN 'AI 사용 한도가 풀리기를 기다려요'
                             WHEN 'provider_paused' THEN '멈춰 둔 AI 서비스가 켜지기를 기다려요'
                             WHEN 'paused_build_nodes' THEN '멈춰 둔 컴퓨터가 켜지기를 기다려요'
                             WHEN 'no_node' THEN '일을 맡을 컴퓨터를 기다려요'
                             WHEN 'workspace_missing' THEN '작업 공간 설정을 기다려요'
                             WHEN 'budget' THEN '예산이 정해지기를 기다려요'
                             WHEN 'no_candidate' THEN '맡을 에이전트를 기다려요'
                             WHEN 'only_makers_left' THEN '맡을 에이전트를 기다려요'
                             WHEN 'judge_not_evaluated' THEN '맡을 에이전트를 기다려요'
                             WHEN 'stuck' THEN '이어서 할 일을 찾지 못했어요'
                             WHEN 'unknown' THEN '실행이 살아 있는지 확인하지 못했어요'
                             WHEN 'seat' THEN '시작할 자리가 나기를 기다려요'
                             WHEN 'lane_full' THEN '시작할 자리가 나기를 기다려요'
                             WHEN 'agent_runs_full' THEN '시작할 자리가 나기를 기다려요'
                             ELSE '이어서 할 차례를 기다려요' END) END AS pending
                 FROM project_items i JOIN projects p ON p.id = i.project_id
                 LEFT JOIN approvals a ON a.item_uid = i.uid
                 LEFT JOIN LATERAL (
                     SELECT NULLIF(r.stage_id, '$budget') AS stage_id,
                         COALESCE(r.evidence->>'error', r.verdict->>'comment') AS text
                     FROM stage_runs r
                     WHERE i.status = 'failed' AND r.item_uid = i.uid AND r.outcome = 'stopped'
                       AND r.revoked_at IS NULL
                     ORDER BY r.settled_at DESC LIMIT 1) f ON true
                 LEFT JOIN LATERAL (
                     SELECT r.stage_id, r.executor->>'tool' AS tool, y.why,
                         max(COALESCE(r.started_at, r.reserved_at)) OVER () AS since,
                         jsonb_agg(jsonb_build_object(
                             'stage', r.stage_id, 'round', n.round,
                             'kind', COALESCE(y.why, CASE
                                 WHEN r.stage_id IN ('implement','make') THEN
                                     CASE WHEN n.round > 1 THEN 'fixing' ELSE 'making' END
                                 WHEN r.stage_id IN ('review','design_review') THEN 'reviewing'
                                 WHEN r.stage_id IN ('ci','check','precheck','pre_devverify','devverify')
                                      OR r.executor->>'tool' = 'ci_status' THEN 'checking'
                                 WHEN r.stage_id = 'merge' THEN 'merging'
                                 WHEN r.stage_id = 'deploy' THEN 'deploy'
                                 WHEN r.stage_id = 'verify' THEN 'verifying'
                                 WHEN r.stage_id = 'land' THEN 'landing'
                                 WHEN r.stage_id = 'design' THEN 'designing'
                                 WHEN r.stage_id = 'close' THEN 'closing'
                                 ELSE 'running' END))) OVER (
                             ORDER BY r.stage_id = 'review' DESC, r.reserved_at, r.stage_id, r.instance_key
                             ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS phases
                     FROM stage_runs r CROSS JOIN LATERAL (SELECT CASE
                         WHEN r.state = 'unknown' THEN 'unknown'
                         WHEN r.state = 'reserved' THEN CASE
                             WHEN r.evidence->'paused_build' = 'true' THEN 'paused_build_nodes'
                             WHEN r.evidence->'idle' = 'true' THEN 'no_node'
                             WHEN r.stage_id IN ('review','design_review') THEN NULL
                             WHEN r.owner = 'coord' OR p.stage_owners->>r.stage_id = 'coord' THEN 'coord'
                             WHEN r.stage_id = 'deploy' THEN 'deploy'
                             ELSE 'seat' END
                         WHEN r.state = 'started' AND (r.stage_id = 'ci' OR r.executor->>'tool' = 'ci_status')
                              AND r.verdict->'report'->'started' IS DISTINCT FROM 'false'::jsonb THEN NULL
                         WHEN r.verdict->'report'->>'status' = 'pending'
                              AND (r.verdict->'report'->>'reason' <> ''
                                   OR r.verdict->'report'->'started' = 'false')
                              AND (r.executor->>'type' = 'tool' OR r.check_after IS NOT NULL)
                             THEN CASE WHEN r.stage_id = 'deploy' THEN 'deploy' ELSE 'result' END END AS why) y
                     CROSS JOIN LATERAL (
                         SELECT count(*) AS round FROM stage_runs t
                         WHERE t.item_uid = r.item_uid AND t.stage_id = r.stage_id
                           AND t.instance_key = r.instance_key AND t.attempt <= r.attempt AND t.kind = 'work'
                           AND (t.outcome IS NULL OR t.outcome NOT IN ('cancelled','not_started','superseded'))) n
                     WHERE r.item_uid = i.uid AND r.state <> 'settled' AND r.revoked_at IS NULL
                       AND r.executor->>'type' IS DISTINCT FROM 'decision'
                     ORDER BY y.why IS NOT DISTINCT FROM 'unknown' DESC, y.why IS NULL DESC,
                         r.stage_id = 'review' DESC, r.reserved_at, r.stage_id LIMIT 1) run ON true
                 LEFT JOIN LATERAL (
                     SELECT string_agg('#' || d.issue_number, ', ' ORDER BY d.issue_number) AS names
                     FROM project_item_deps e JOIN project_items d ON d.uid = e.depends_on_uid
                     WHERE i.status = 'waiting' AND e.item_uid = i.uid
                       AND d.released_at IS NULL) needs ON true
                 CROSS JOIN LATERAL (SELECT CASE
                     WHEN i.status = 'failed' THEN jsonb_build_object(
                         'reason', 'failed', 'text', COALESCE(f.text, '멈추기로 골랐어요.'))
                     WHEN i.board_stage = '$done' THEN NULL
                     WHEN a.request_id IS NOT NULL THEN jsonb_build_object(
                         'reason', 'approval', 'text', a.text, 'decision_request_id', a.request_id)
                     WHEN i.hold_reason IS NOT NULL THEN jsonb_build_object(
                         'reason', i.hold_reason, 'text', i.hold_text, 'condition', i.hold_condition)
                     ELSE (SELECT jsonb_build_object('reason', 'agent_question',
                         'text', concat('담당 에이전트: ', r.evidence->'limit_review'->'recipient'->>0,
                           E'\n질문: ', r.evidence->'limit_review'->>'topic',
                           E'\n물은 시각: ', r.evidence->'limit_review'->>'sent_at'),
                         'decision_request_id', NULL)
                         FROM stage_runs r WHERE r.item_uid = i.uid AND r.state <> 'settled'
                           AND r.revoked_at IS NULL AND r.kind = 'limit'
                           AND r.evidence->'limit_review'->'sent' = 'true'::jsonb
                           AND r.evidence->'limit_review'->>'escalation' IS NULL
                           AND jsonb_typeof(r.evidence->'limit_review'->'recipient'->0) = 'string'
                           AND jsonb_typeof(r.evidence->'limit_review'->'topic') = 'string'
                           AND jsonb_typeof(r.evidence->'limit_review'->'sent_at') = 'string'
                         ORDER BY r.reserved_at DESC, r.id LIMIT 1) END AS waiting) w
                 CROSS JOIN LATERAL (SELECT CASE
                     WHEN w.waiting->>'reason' <> 'agent_question'
                          OR i.status NOT IN ('waiting', 'ready', 'running', 'needs_decision') THEN NULL
                     WHEN run.why = 'unknown' OR run.stage_id IS NOT NULL AND run.why IS NULL THEN run.why
                     WHEN i.status = 'waiting' THEN 'needs'
                     WHEN p.status = 'planned' THEN 'planned'
                     WHEN p.control <> 'running' THEN 'stopped'
                     WHEN run.stage_id IS NULL AND p.stage_owners->>i.board_stage = 'coord' THEN 'coord'
                     ELSE COALESCE(run.why, i.status_reason->'waiting'->0->>'reason', CASE
                         WHEN i.status_reason ? 'shadow' THEN 'coord'
                         WHEN i.status = 'ready' THEN 'seat'
                         WHEN EXISTS (SELECT 1 FROM stage_runs r
                                      WHERE r.item_uid = i.uid AND r.state <> 'settled'
                                        AND r.evidence->'limit_review' ? 'origin'
                                        AND r.evidence->'limit_review'->>'escalation' IS NULL)
                             THEN 'review'
                         WHEN i.status = 'needs_decision' THEN 'asking' END) END AS reason,
                     COALESCE(run.stage_id,
                         CASE WHEN p.stage_owners->>i.board_stage = 'coord' THEN i.board_stage END,
                         i.status_reason->'waiting'->0->>'stage', i.status_reason->'shadow'->0->>0) AS stage) c),
             listed AS (
                 SELECT placed.*, CASE WHEN pause IS NULL AND active IS NOT NULL THEN active
                     ELSE jsonb_build_array(jsonb_build_object(
                         'stage', CASE WHEN pause = 'approval' THEN place ELSE COALESCE(pending_stage, place) END,
                         'round', 0,
                         'kind', COALESCE(pause, 'running'))) END AS phases
                 FROM placed) ",
            $rest
        )
    };
}

pub(super) struct PhaseClock {
    ids: Vec<Uuid>,
    before: Json<serde_json::Value>,
}

impl PhaseClock {
    pub(super) async fn read(conn: &mut PgConnection, ids: Vec<Uuid>) -> Read<Self> {
        let before = sqlx::query_scalar(listed!(
            "SELECT COALESCE(jsonb_object_agg(uid, phases), '{}') FROM listed WHERE uid = ANY($1)"
        ))
        .bind(&ids)
        .fetch_one(conn)
        .await?;
        Ok(Self { ids, before })
    }

    pub(super) async fn sync(self, conn: &mut PgConnection) -> Read<()> {
        sqlx::query(listed!(
            "UPDATE project_items i SET stage_entered_at = NOW(), revision = i.revision + 1
             FROM listed l WHERE l.uid = ANY($1) AND i.uid = l.uid
               AND i.stage_entered_at < NOW() AND l.phases IS DISTINCT FROM $2::jsonb->(l.uid::text)"
        ))
        .bind(self.ids)
        .bind(self.before)
        .execute(conn)
        .await?;
        Ok(())
    }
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
    let ids: Vec<_> = rows.iter().map(|row| row.0.id.clone()).collect();
    let counted: Vec<(String, String, i64, i64, i64)> = sqlx::query_as(listed!(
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

pub async fn project(
    conn: &mut PgConnection,
    id: &str,
    sync_minutes: u64,
) -> super::error::Result<Option<ProjectCard>> {
    let by = ProjectFilter {
        id: Some(id),
        ..ProjectFilter::default()
    };
    let Some(mut card) = projects(conn, by, None, 1, sync_minutes).await?.pop() else {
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
    card.controls = Some(controls(conn, id).await?);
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

async fn controls(conn: &mut PgConnection, id: &str) -> super::error::Result<ProjectControls> {
    let project = super::find(conn, id).await?;
    let activity = Activity::read(conn, id).await?;
    let quiet = activity.quiet().is_ok();
    let can_resume = project.control == Control::Stopped && quiet;
    let event_seq =
        sqlx::query_scalar("SELECT COALESCE(MAX(seq),0) FROM project_events WHERE project_id=$1")
            .bind(id)
            .fetch_one(&mut *conn)
            .await?;
    let rows: Vec<Json<ProjectTaskState>> = sqlx::query_scalar(listed!(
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
    )).bind(id).bind(can_resume).fetch_all(conn).await?;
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
    by: ItemFilter<'_>,
    before: Option<i64>,
    limit: i64,
) -> Read<Vec<(i64, ProjectItemCard)>> {
    let rows: Vec<(i64, Json<ProjectItemCard>)> = sqlx::query_as(listed!(
        "SELECT i.item_seq, jsonb_build_object(
                    'id', i.id, 'project_id', i.project_id, 'revision', i.revision,
                    'status', i.status, 'title', i.title, 'board_stage', i.place,
                    'stage_entered_at', i.since, 'phases', i.phases, 'waiting', i.waiting, 'pending', i.pending,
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
           AND ($3::TEXT IS NULL OR i.place = $3) AND (NOT $4 OR i.waiting IS NOT NULL)
           AND ($5::BIGINT IS NULL OR i.item_seq < $5)
         ORDER BY i.item_seq DESC LIMIT $6"
    ))
    .bind(project)
    .bind(by.id)
    .bind(by.board_stage)
    .bind(by.waiting)
    .bind(before)
    .bind(limit)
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
