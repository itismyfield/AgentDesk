pub mod artifacts;
pub mod board;
pub mod control;
mod error;
pub mod evals;
pub mod events;
pub mod items;
pub mod moving;
pub mod notices;
mod opened;
pub(crate) mod phases;
pub mod pipelines;
mod repeats;
pub mod runs;
pub mod session_seat;
pub mod split;
#[cfg(test)]
mod tests;
pub mod waiting;

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::domain::pipeline::{Definition, Problem, WorkspaceConfig};
use error::Result;
pub use error::{Cause, ProjectError, conflict, invalid, missing};
use events::{Place, record};

use crate::domain::pipeline::{ProjectInput, ProjectStatus, StopMode};

pub type Workspaces = BTreeMap<String, WorkspaceConfig>;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectControl"))]
pub enum Control {
    Running,
    Stopping,
    Stopped,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
pub struct Project {
    pub id: String,
    pub workspace_id: String,
    pub name: String,
    pub repo: Option<String>,
    pub umbrella_issue: Option<i64>,
    pub status: ProjectStatus,
    pub control: Control,
    pub stop_mode: Option<StopMode>,
    pub control_epoch: i64,
    pub max_active_items: i32,
    pub decision_agent: Option<String>,
    pub wake_owner: bool,
    pub paid_cap_usd: Option<f64>,
    pub pipeline_revision: i64,
    pub revision: i64,
    pub description: String,
    pub private: bool,
    pub owner_user_id: String,
    pub goals: Vec<Value>,
}

fn named(id: &str) -> Result<()> {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_';
    if (1..=64).contains(&id.len()) && id.bytes().all(plain) {
        return Ok(());
    }
    Err(invalid("id_invalid", "ID는 영문 소문자, 숫자, -, _ 1~64자입니다.").with_context("id", id))
}

fn fresh(what: &str, expected: i64, stored: i64) -> Result<()> {
    if expected == stored {
        return Ok(());
    }
    let reason = format!("{what}_revision_conflict");
    let changed = conflict(&reason, "그사이 바뀌었습니다. 다시 읽고 고치세요.");
    Err(changed.with_context("revision", stored))
}

fn parsed<T: DeserializeOwned>(fields: Map<String, Value>) -> Result<T> {
    let parsed = serde_json::from_value(Value::Object(fields));
    parsed.map_err(|error| invalid("invalid_body", error.to_string()))
}

fn fields(source: &impl Serialize) -> Map<String, Value> {
    match json!(source) {
        Value::Object(fields) => fields,
        _ => Map::new(),
    }
}

fn overlaid<I, T>(row: &impl Serialize, patch: Map<String, Value>) -> Result<(I, T)>
where
    I: Default + DeserializeOwned + Serialize,
    T: DeserializeOwned,
{
    let editable = fields(&I::default());
    let mut row = fields(row);
    let mut input = row.clone();
    input.retain(|field, _| editable.contains_key(field));
    input.extend(patch);
    let input: I = parsed(input)?;
    row.extend(fields(&input));
    Ok((input, parsed(row)?))
}

pub fn refused(problems: Vec<Problem>) -> ProjectError {
    let refused = invalid("pipeline_invalid", "정의에 고칠 곳이 있습니다.");
    refused.with_context("problems", problems)
}

pub fn parse_definition(source: &Value) -> Result<Definition> {
    Definition::parse(source).map_err(refused)
}

impl Project {
    async fn definition(&self, conn: &mut PgConnection) -> Result<Definition> {
        let value: Value = sqlx::query_scalar(
            "SELECT definition FROM project_pipeline_revisions WHERE project_id=$1 AND revision=$2",
        )
        .bind(&self.id)
        .bind(self.pipeline_revision)
        .fetch_one(conn)
        .await?;
        parse_definition(&value)
    }

    pub async fn goal_states(&self, db: &mut PgConnection) -> Result<Vec<Value>> {
        events::goals(db, &self.id, &self.goals, self.pipeline_revision).await
    }

    pub fn check_goals(
        &self,
        workspaces: &Workspaces,
        definition: &crate::domain::pipeline::Definition,
    ) -> Result<()> {
        if self.goals.len() > 10 {
            return Err(
                invalid("goals_limit", "목표는 10개까지 적으세요.").with_context("field", "goals")
            );
        }
        let mut ids = std::collections::BTreeSet::new();
        for (i, goal) in self.goals.iter().enumerate() {
            let bad = |field: &str| {
                let path = format!("goals[{i}].{field}");
                invalid(
                    "goal_invalid",
                    format!("{path} 칸을 확인하세요. 무료 판정 도구에 등록된 숫자만 쓸 수 있어요."),
                )
                .with_context("field", path)
            };
            let text = |key: &str| {
                goal[key]
                    .as_str()
                    .filter(|v| !v.trim().is_empty())
                    .ok_or_else(|| bad(key))
            };
            if !ids.insert(text("id")?) {
                return Err(bad("id"));
            }
            text("text")?;
            let stage = definition
                .stage(text("stage")?)
                .filter(|s| s.judges().is_some());
            let call = stage.and_then(|s| s.tool()).ok_or_else(|| bad("stage"))?;
            let tool = workspaces
                .get(&self.workspace_id)
                .and_then(|ws| ws.regular_tool(&call.tool))
                .filter(|t| t.paid.is_none())
                .ok_or_else(|| bad("stage"))?;
            let measure = text("measure")?;
            if !tool.measures.iter().any(|m| m == measure) {
                return Err(bad("measure"));
            }
            if !goal["value"].is_number() {
                return Err(bad("value"));
            }
            crate::domain::pipeline::goal_met(goal, &goal["value"]).ok_or_else(|| bad("op"))?;
            if goal.get("reports").is_some_and(|v| !v.is_object()) {
                return Err(bad("reports"));
            }
            for key in goal.as_object().into_iter().flat_map(|obj| obj.keys()) {
                if !matches!(
                    key.as_str(),
                    "id" | "text" | "stage" | "measure" | "op" | "value" | "reports"
                ) {
                    return Err(bad(key));
                }
            }
        }
        Ok(())
    }

    async fn reset_goals(&self, tx: &mut PgConnection, old: &Project, actor: &str) -> Result<()> {
        for goal in self.goals.iter().filter(|g| !old.goals.contains(g)) {
            record(tx, self.at(), "goal_reset", actor, json!({"id":goal["id"]})).await?;
        }
        Ok(())
    }

    pub async fn choose_goal(
        &self,
        tx: &mut PgConnection,
        actor: &str,
        id: &Value,
        value: &Value,
    ) -> Result<()> {
        let mut next = self.clone();
        next.goals.retain_mut(|g| {
            if g["id"] != *id {
                return true;
            }
            g["value"] = value.clone();
            value.is_number()
        });
        next.revision += 1;
        next.reset_goals(tx, self, actor).await?;
        write(tx, &next).await?;
        record(
            tx,
            self.at(),
            "project_changed",
            actor,
            json!({"goals":next.goals}),
        )
        .await
    }

    pub fn editable(&self) -> Result<()> {
        if self.control == Control::Stopping {
            return Err(conflict(
                "project_stopping",
                "멈추는 중입니다. 멈춘 뒤에 고치세요.",
            ));
        }
        Ok(())
    }

    async fn edit_at(&self, conn: &mut PgConnection, touches_runs: bool) -> Result<()> {
        if !touches_runs && self.control != Control::Stopped {
            return self.editable();
        }
        Activity::read(conn, &self.id)
            .await?
            .edit(self, touches_runs)
    }

    fn check_version(&self, epoch: Option<i64>, definition: Option<i64>) -> Result<()> {
        if epoch.is_some_and(|epoch| self.control_epoch != epoch) {
            return Err(conflict(
                "control_epoch_conflict",
                "그 사이 프로젝트 상태가 바뀌었어요. 새로고침한 뒤 다시 시도해 주세요.",
            ));
        }
        if let Some(expected) = definition {
            fresh("pipeline", expected, self.pipeline_revision)?;
        }
        Ok(())
    }

    fn allows_stop(&self, mode: StopMode, has_sessions: bool) -> bool {
        let immediate = mode == StopMode::Immediate;
        match self.control {
            Control::Running => true,
            Control::Stopping => immediate && self.stop_mode == Some(StopMode::Finish),
            Control::Stopped => immediate && has_sessions,
        }
    }

    fn shows_to(&self, owner: &str) -> bool {
        !self.private || self.owner_user_id == owner
    }

    pub fn live(&self) -> bool {
        self.status == ProjectStatus::Active && self.control == Control::Running
    }

    pub fn at(&self) -> Place<'_> {
        Place {
            project: &self.id,
            item: None,
            run: None,
        }
    }
}

#[derive(sqlx::FromRow)]
struct Activity {
    sessions: i64,
    unsettled: i64,
    unknown: i64,
    external: i64,
    working: bool,
}

impl Activity {
    async fn read(conn: &mut PgConnection, id: &str) -> Result<Self> {
        let sessions = sessions(conn, id).await?.len() as i64;
        Ok(sqlx::query_as(
            "SELECT $2::bigint AS sessions, count(*) AS unsettled,
                count(*) FILTER (WHERE r.state = 'unknown') AS unknown,
                count(*) FILTER (WHERE r.executor->>'type' = 'tool' AND r.started_at IS NOT NULL
                                 AND r.handle IS NOT NULL
                                 OR r.executor->>'type' = 'agent' AND r.node_id LIKE 'cloud:%' AND r.state <> 'reserved') AS external,
                COALESCE(bool_or(r.kind = 'work' AND r.executor->>'type' = 'agent'
                 AND (r.state IN ('started', 'unknown') OR r.state = 'consumed' AND r.node_id IS NOT NULL
                    AND (r.node_id LIKE 'cloud:%' OR r.check_after IS NULL AND r.evidence->>'error' IS NULL))), false) AS working
             FROM project_items i JOIN stage_runs r ON r.item_uid = i.uid
             WHERE i.project_id = $1 AND r.state <> 'settled'",
        ).bind(id).bind(sessions).fetch_one(conn).await?)
    }

    fn quiet(&self) -> Result<()> {
        match (self.sessions, self.unsettled) {
            (0, 0) => Ok(()),
            (0, _) => Err(conflict("project_busy", "실행이 끝나야 합니다.")),
            _ => Err(Self::session_live()),
        }
    }

    fn session_live() -> ProjectError {
        conflict(
            "project_session_live",
            "작업이나 리뷰 세션을 먼저 끝내세요.",
        )
    }

    fn edit(&self, project: &Project, touches_runs: bool) -> Result<()> {
        project.editable()?;
        if project.control == Control::Stopped {
            return self.quiet();
        }
        if touches_runs && self.working {
            return Err(Self::session_live());
        }
        Ok(())
    }
}

pub async fn sessions(conn: &mut PgConnection, project: &str) -> Result<Vec<String>> {
    let rows = sqlx::query_scalar(
        "SELECT DISTINCT s.session_key FROM project_items i JOIN stage_runs r ON r.item_uid = i.uid
         JOIN sessions s ON s.agent_id = r.executor->>'agent'
             AND r.evidence->>'thread_id' = COALESCE(NULLIF(s.thread_channel_id, ''), s.channel_id)
         WHERE i.project_id = $1 AND r.kind = 'work' AND r.executor->>'type' = 'agent' AND s.status NOT IN ('disconnected', 'aborted')",
    );
    Ok(rows.bind(project).fetch_all(conn).await?)
}

async fn one<T>(conn: &mut PgConnection, sql: &'static str, id: &str) -> Result<Option<T>>
where
    T: DeserializeOwned + Send + Unpin + 'static,
{
    let row: Option<Json<T>> = sqlx::query_scalar(sql)
        .bind(id)
        .fetch_optional(conn)
        .await?;
    Ok(row.map(|row| row.0))
}

pub async fn find(conn: &mut PgConnection, id: &str) -> Result<Project> {
    let found = one(conn, "SELECT to_jsonb(p) FROM projects p WHERE id = $1", id).await?;
    found.ok_or_else(|| missing("project", id))
}

pub async fn list(pool: &PgPool) -> Result<Vec<Project>> {
    let rows = sqlx::query_scalar("SELECT to_jsonb(p) FROM projects p ORDER BY id");
    let rows: Vec<Json<Project>> = rows.fetch_all(pool).await?;
    Ok(rows.into_iter().map(|row| row.0).collect())
}

pub(super) async fn share(conn: &mut PgConnection, id: &str) -> Result<Project> {
    let sql = "SELECT to_jsonb(p) FROM projects p WHERE id = $1 FOR SHARE";
    let found = one(conn, sql, id).await?;
    found.ok_or_else(|| missing("project", id))
}

pub async fn lock(conn: &mut PgConnection, id: &str) -> Result<Project> {
    let sql = "SELECT to_jsonb(p) FROM projects p WHERE id = $1 FOR UPDATE";
    let found = one(conn, sql, id).await?;
    found.ok_or_else(|| missing("project", id))
}

macro_rules! columns {
    () => {
        "id, workspace_id, name, repo, umbrella_issue, status, control, stop_mode, control_epoch,
         max_active_items, decision_agent, wake_owner, paid_cap_usd, pipeline_revision, revision,
         description, private, owner_user_id, goals"
    };
}

async fn write(conn: &mut PgConnection, project: &Project) -> Result<()> {
    sqlx::query(concat!(
        "UPDATE projects SET (",
        columns!(),
        ", updated_at) = (SELECT ",
        columns!(),
        ", NOW() FROM jsonb_populate_record(NULL::projects, $1)) WHERE id = $1->>'id'"
    ))
    .bind(Json(project))
    .execute(conn)
    .await?;
    Ok(())
}

async fn write_transition(conn: &mut PgConnection, project: &Project) -> Result<()> {
    let ids = sqlx::query_scalar(
        "SELECT uid FROM project_items WHERE project_id = $1
         AND status IN ('ready','running','needs_decision') ORDER BY uid FOR UPDATE",
    )
    .bind(&project.id)
    .fetch_all(&mut *conn)
    .await?;
    if ids.is_empty() {
        return write(conn, project).await;
    }
    let clock = phases::PhaseClock::read(conn, ids).await?;
    write(conn, project).await?;
    clock.sync(conn).await?;
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "PipelineShared"))]
pub struct Shared {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    pub project: Option<String>,
    pub revision: i64,
    pub bind: BTreeMap<String, String>,
    pub stages: Vec<SharedStage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    pub newer: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "PipelineSharedStage"))]
pub struct SharedStage {
    pub source: String,
    pub id: String,
    pub source_digest: String,
    pub digest: String,
}

#[derive(Clone, Debug, Default)]
pub struct Expanded {
    pub definition: Value,
    pub uses: Vec<Shared>,
    asked: bool,
}

impl Expanded {
    pub fn plain(definition: Value) -> Self {
        Self {
            definition,
            ..Self::default()
        }
    }

    fn stored(&self) -> Option<Json<&Vec<Shared>>> {
        (!self.uses.is_empty()).then_some(Json(&self.uses))
    }
}

async fn revise(
    conn: &mut PgConnection,
    project: &Project,
    ready: &Expanded,
    actor: &str,
    reason: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO project_pipeline_revisions (id, project_id, revision, definition, actor, reason, uses)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(Uuid::new_v4())
    .bind(&project.id)
    .bind(project.pipeline_revision)
    .bind(&ready.definition)
    .bind(actor)
    .bind(reason)
    .bind(ready.stored())
    .execute(conn)
    .await?;
    Ok(())
}

pub(super) async fn claim_issue(
    conn: &mut PgConnection,
    (repo, number): (&str, i64),
    project: Option<&str>,
    item: Option<Uuid>,
) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('project_issue'))")
        .execute(&mut *conn)
        .await?;
    let owner: Option<String> = sqlx::query_scalar(
        "SELECT project_id FROM project_items
         WHERE closes_issue AND repo = $1 AND issue_number = $2 AND uid IS DISTINCT FROM $4
         UNION ALL
         SELECT id FROM projects
         WHERE repo = $1 AND umbrella_issue = $2 AND id IS DISTINCT FROM $3
         LIMIT 1",
    )
    .bind(repo)
    .bind(number)
    .bind(project)
    .bind(item)
    .fetch_optional(conn)
    .await?;
    match owner {
        Some(owner) => Err(error::taken().with_context("project_id", owner)),
        None => Ok(()),
    }
}

fn configured_repo(repo: &str) -> Option<String> {
    let config = crate::config::snapshot()?;
    let github = &config.github;
    let mut listed = github.repos.iter().chain(github.repo_dirs.keys());
    listed
        .find(|id| id.contains('/') && id.trim().eq_ignore_ascii_case(repo))
        .map(|id| id.trim().to_owned())
}

async fn admit(
    pool: &PgPool,
    conn: &mut PgConnection,
    next: &Project,
    before: Option<&Project>,
) -> Result<()> {
    let place = |by: &Project| (by.repo.clone(), by.umbrella_issue);
    if before.map(place) == Some(place(next)) {
        return Ok(());
    }
    sqlx::query(
        "UPDATE projects SET umbrella_title = NULL, umbrella_state = NULL,
             github_synced_at = NULL, github_error = NULL WHERE id = $1",
    )
    .bind(&next.id)
    .execute(&mut *conn)
    .await?;
    let Some(repo) = &next.repo else {
        return match next.umbrella_issue {
            Some(_) => Err(invalid(
                "project_invalid",
                "부모 이슈에는 저장소가 있어야 해요.",
            )),
            None => Ok(()),
        };
    };
    let known =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM github_repos WHERE LOWER(id) = $1)");
    if !known.bind(repo).fetch_one(&mut *conn).await? {
        let Some(listed) = configured_repo(repo) else {
            let refused = invalid("repo_not_registered", "등록한 저장소가 아닙니다.");
            return Err(refused.with_context("repo", repo));
        };
        let registered = crate::db::postgres::register_repo(pool, &listed).await;
        registered.map_err(sqlx::Error::Protocol)?;
    }
    match next.umbrella_issue {
        Some(number) => claim_issue(conn, (repo, number), Some(&next.id), None).await,
        None => Ok(()),
    }
}

fn valid(input: &ProjectInput) -> Result<()> {
    named(&input.id)?;
    if input.name.trim().is_empty() || !(1..=100).contains(&input.max_active_items) {
        let rule = "이름이 있어야 하고 max_active_items는 1~100입니다.";
        return Err(invalid("project_invalid", rule));
    }
    Ok(())
}

pub async fn create(
    pool: &PgPool,
    input: &ProjectInput,
    ready: &Expanded,
    actor: &str,
    workspaces: &Workspaces,
) -> Result<Project> {
    valid(input)?;
    let project = Project {
        id: input.id.clone(),
        workspace_id: input.workspace_id.clone(),
        name: input.name.clone(),
        repo: input.repo.as_ref().map(|repo| repo.to_lowercase()),
        umbrella_issue: input.umbrella_issue,
        status: input.status,
        control: Control::Running,
        stop_mode: None,
        control_epoch: 1,
        max_active_items: input.max_active_items,
        decision_agent: input.decision_agent.clone(),
        wake_owner: input.wake_owner,
        paid_cap_usd: None,
        pipeline_revision: 1,
        revision: 1,
        description: input.description.clone(),
        private: input.private,
        owner_user_id: input.owner_user_id.clone(),
        goals: input.goals.clone(),
    };
    let mut tx = pool.begin().await?;
    if !project.goals.is_empty() {
        project.check_goals(workspaces, &parse_definition(&ready.definition)?)?;
    }
    admit(pool, &mut tx, &project, None).await?;
    sqlx::query(concat!(
        "INSERT INTO projects (",
        columns!(),
        ") SELECT ",
        columns!(),
        " FROM jsonb_populate_record(NULL::projects, $1)"
    ))
    .bind(Json(&project))
    .execute(&mut *tx)
    .await?;
    revise(&mut tx, &project, ready, actor, "create").await?;
    record(
        &mut tx,
        project.at(),
        "project_created",
        actor,
        json!(input),
    )
    .await?;
    tx.commit().await?;
    Ok(project)
}

pub async fn patch(
    pool: &PgPool,
    id: &str,
    expected: i64,
    mut patch: Map<String, Value>,
    (actor, agent): (&str, bool),
    workspaces: &Workspaces,
) -> Result<Project> {
    let mut tx = pool.begin().await?;
    let project = lock(&mut tx, id).await?;
    project.edit_at(&mut tx, false).await?;
    let mut version = |field| {
        patch
            .remove(field)
            .map(|v| {
                v.as_i64()
                    .ok_or_else(|| invalid("invalid_body", "정수 버전이 필요합니다."))
            })
            .transpose()
    };
    project.check_version(
        version("expected_control_epoch")?,
        version("expected_pipeline_revision")?,
    )?;
    if patch.get("status") == Some(&json!("active")) && project.status == ProjectStatus::Planned {
        if project.control != Control::Running {
            return Err(conflict("not_running", "중단을 해제한 뒤 시작하세요."));
        }
        Activity::read(&mut tx, id).await?.quiet()?;
    }
    fresh("project", expected, project.revision)?;
    let changes = json!(patch);
    let (input, mut next): (ProjectInput, Project) = overlaid(&project, patch)?;
    valid(&input)?;
    if next.goals != project.goals {
        if agent && project.goals.iter().any(|g| !next.goals.contains(g)) {
            return Err(conflict(
                "goal_owner_required",
                "기존 목표는 사용자만 바꾸거나 뺄 수 있어요.",
            ));
        }
        let definition = project.definition(&mut tx).await?;
        next.check_goals(workspaces, &definition)?;
        next.reset_goals(&mut tx, &project, actor).await?;
    }
    if (&next.id, &next.workspace_id) != (&project.id, &project.workspace_id) {
        let rule = "ID와 워크스페이스는 만든 뒤에 바꾸지 않습니다.";
        return Err(invalid("project_invalid", rule));
    }
    next.repo = next.repo.map(|repo| repo.to_lowercase());
    admit(pool, &mut tx, &next, Some(&project)).await?;
    next.revision += 1;
    if next.status != project.status {
        write_transition(&mut tx, &next).await?;
    } else {
        write(&mut tx, &next).await?;
    }
    record(&mut tx, next.at(), "project_changed", actor, changes).await?;
    tx.commit().await?;
    Ok(next)
}
