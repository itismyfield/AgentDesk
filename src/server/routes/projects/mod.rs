pub(super) mod artifacts;
pub(super) mod items;
mod pipeline_options;
pub(super) mod runs;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::pool::PoolConnection;
use sqlx::{PgPool, Postgres, Transaction};

use super::etag::revalidated;
use super::request_actor::{DashboardState, OriginRule, RequestActor, resolve, same_origin};
use super::respond::{
    Reply, cursor_position, database_unavailable, default_limit, next_cursor, page_limit,
    strict_body, strict_query, trimmed_nonempty,
};
use crate::app_state::AppState;
use crate::config::{Config, WorkspaceConfig, workspaces::ordered};
use crate::db::decisions::inbox::SNAPSHOT;
use crate::db::projects::board::{self, ProjectCard, ProjectFilter};
use crate::db::projects::{
    self, Cause, Project, ProjectError, conflict, control, invalid, missing, pipelines,
};
use crate::domain::pipeline::{Command, ProjectInput, ProjectStatus, StopMode};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::server::single_flight::KeyedLocks;
use crate::services::chat::agentdesk_config::save_worktree_dirs;
use crate::services::git::project_repo;
use crate::services::git::worktree_resolver::{mount_point, real_place, writable_place};
use crate::services::platform::lasting_node_name;
use crate::services::project_engine::agent::registered_parent;
use crate::services::routines::discord_port::{RoutineBotHttpPort, forward_receipt};
use crate::services::routines::provider_choice::{
    AgentProviderChannels, ProviderChoice, ProviderRouteError, channel_snowflake,
};

pub type Body<T> = Result<Json<T>, JsonRejection>;
type Asked<T> = Result<Query<T>, QueryRejection>;
type Bots = Option<Arc<dyn RoutineBotHttpPort>>;

#[derive(Clone)]
pub struct Site {
    pool: Option<PgPool>,
    config: Arc<Config>,
    dashboard: DashboardState,
    node: String,
    bots: Bots,
}

impl<R: RoutineBotHttpPort + 'static> From<&AppState<R>> for Site {
    fn from(state: &AppState<R>) -> Self {
        let (pool, config) = (state.pg_pool.clone(), state.config.clone());
        Self {
            dashboard: DashboardState::new(pool.clone(), config.discord.owner_id),
            node: state.cluster_instance_id.clone().unwrap_or_default(),
            bots: state.health_registry.clone().map(|bots| bots as _),
            pool,
            config,
        }
    }
}

pub struct Scope {
    pool: PgPool,
    config: Arc<Config>,
    bots: Bots,
}

impl FromRequestParts<Site> for Scope {
    type Rejection = AppError;

    async fn from_request_parts(_: &mut Parts, site: &Site) -> AppResult<Self> {
        let pool = site.pool.clone();
        let pool = pool.ok_or_else(|| AppError::database("postgres pool unavailable"))?;
        let config = crate::config::snapshot().unwrap_or_else(|| site.config.clone());
        let bots = site.bots.clone();
        Ok(Self { pool, config, bots })
    }
}

pub struct Author(String, bool);

impl FromRequestParts<Site> for Author {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, site: &Site) -> AppResult<Self> {
        match resolve(&site.dashboard, &parts.headers).await? {
            RequestActor::Agent(id) => Ok(Self(id, true)),
            RequestActor::User(user) => {
                let Extension(origin): Extension<OriginRule> =
                    Extension::from_request_parts(parts, site)
                        .await
                        .map_err(|error| AppError::internal(error.body_text()))?;
                same_origin(&origin, &parts.headers)?;
                Ok(Self(user.user.user_id, false))
            }
        }
    }
}

fn error(error: impl Into<ProjectError>) -> AppError {
    let error = error.into();
    let (status, code) = match error.cause {
        Cause::Invalid => (StatusCode::UNPROCESSABLE_ENTITY, ErrorCode::Validation),
        Cause::Conflict => (StatusCode::CONFLICT, ErrorCode::Conflict),
        Cause::Missing => (StatusCode::NOT_FOUND, ErrorCode::NotFound),
        Cause::Database => (StatusCode::INTERNAL_SERVER_ERROR, ErrorCode::Database),
        Cause::ReadUnavailable => (StatusCode::SERVICE_UNAVAILABLE, ErrorCode::Database),
    };
    let answer = AppError::new(status, code, error.message);
    let context = error.context.into_iter();
    context.fold(answer, |answer, (key, value)| {
        answer.with_context(key, value)
    })
}

fn json_result<T>(result: Result<T, ProjectError>) -> AppResult<Json<T>> {
    result.map(Json).map_err(error)
}

impl Scope {
    async fn conn(&self) -> AppResult<PoolConnection<Postgres>> {
        self.pool.acquire().await.map_err(error)
    }

    async fn project(&self, id: &str) -> AppResult<Project> {
        let found = projects::find(&mut *self.conn().await?, id).await;
        found.map_err(error)
    }

    async fn snapshot(&self) -> AppResult<Transaction<'static, Postgres>> {
        self.pool
            .begin_with(SNAPSHOT)
            .await
            .map_err(database_unavailable)
    }

    fn sync_minutes(&self) -> u64 {
        self.config.github.sync_interval_minutes
    }

    async fn card(&self, id: &str) -> AppResult<ProjectCard> {
        let mut tx = self.snapshot().await?;
        board::project(&mut tx, id, self.sync_minutes())
            .await
            .map_err(error)
    }

    async fn response(&self, id: &str, repo: Option<String>) -> AppResult<ProjectResponse> {
        let local_repo_warning = match repo {
            Some(id) => project_repo(&self.config, id).await.err(),
            None => None,
        };
        Ok(ProjectResponse {
            project: self.card(id).await?,
            local_repo_warning,
        })
    }

    fn sync(&self, project: &Project) {
        static SYNCING: LazyLock<KeyedLocks> = LazyLock::new(KeyedLocks::default);
        let (pool, config, id) = (self.pool.clone(), self.config.clone(), project.id.clone());
        SYNCING.spawn_if_idle(&project.id, async move {
            let synced = crate::github::sync::sync_project(&pool, &config.workspaces, &id).await;
            if let Err(error) = synced {
                tracing::warn!(project = %id, %error, "project not synced");
            }
        });
    }

    fn workspace(&self, id: &str) -> AppResult<&WorkspaceConfig> {
        let found = self.config.workspaces.get(id);
        found.ok_or_else(|| error(missing("workspace", id)))
    }

    async fn channels(&self, agent: &str) -> AppResult<Option<AgentProviderChannels>> {
        match AgentProviderChannels::load(&self.pool, agent).await {
            Ok(channels) => Ok(Some(channels)),
            Err(ProviderRouteError::Database(error)) => Err(AppError::database(error)),
            Err(_) => Ok(None),
        }
    }

    async fn check(&self, workspace: &str, source: &Value) -> AppResult<()> {
        let workspace = self.workspace(workspace)?;
        crate::services::project_engine::rules::check(
            &self.pool,
            workspace,
            &self.config.projects.resources,
            source,
        )
        .await
        .map_err(error)
    }

    async fn save_definition(
        &self,
        id: &str,
        wanted: (i64, bool),
        source: impl Into<pipelines::Draft>,
        actor: &str,
        why: &str,
    ) -> AppResult<pipelines::Saved> {
        pipelines::save(
            &self.pool,
            id,
            wanted,
            source,
            actor,
            why,
            &self.config.workspaces,
        )
        .await
        .map_err(error)
    }

    async fn asks(
        &self,
        workspace: &str,
        agent: Option<&str>,
        selected: Option<&str>,
    ) -> AppResult<Option<String>> {
        let agent = agent.unwrap_or(&self.workspace(workspace)?.decision_agent);
        let channels = self.channels(agent).await?;
        if let Some(id) = selected {
            let refused = || {
                AppError::new(
                    StatusCode::BAD_REQUEST,
                    ErrorCode::Validation,
                    "담당 에이전트의 채널 또는 그 아래에 있는 스레드 ID를 적으세요.",
                )
                .with_context("reason", "owner_channel_invalid")
            };
            let id = id
                .parse::<u64>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(refused)?;
            let channels = channels.ok_or_else(refused)?;
            if let Some((provider, _)) = channels.registered_parent(id, None) {
                if let Some(bots) = &self.bots {
                    let target = bots
                        .input_target(provider.as_str(), id, false)
                        .await
                        .map_err(|_| refused())?;
                    if !target.has_category(id).await.map_err(|_| refused())? {
                        return Err(refused());
                    }
                }
                return Ok(None);
            }
            let bots = self.bots.as_ref().ok_or_else(refused)?;
            for provider in channels.owner_providers() {
                let Ok((name, parent)) =
                    registered_parent(&channels, agent, Some(provider.as_str()))
                else {
                    continue;
                };
                let Ok(target) = bots.input_target(&name, parent, true).await else {
                    continue;
                };
                if let Ok(Some(found)) = target.read_parent(id).await
                    && found == parent
                    && channels.registered_parent(parent, None).is_some()
                    && target.has_category(parent).await.map_err(|_| refused())?
                {
                    return Ok(Some(parent.to_string()));
                }
            }
            return Err(refused());
        }
        let route = channels.map(|by| by.route(agent, &ProviderChoice::default()));
        let route = route.and_then(Result::ok);
        let route = route.and_then(|by| Some((by.provider, channel_snowflake(&by.channel)?)));
        let found = match (&route, &self.bots) {
            (Some((provider, channel)), Some(bots)) => {
                let target = bots.input_target(provider.as_str(), *channel, false).await;
                let unknown = |by| conflict("decision_target_unknown", format!("{by}"));
                let target = target.map_err(|by| error(unknown(by)))?;
                target
                    .has_category(*channel)
                    .await
                    .map_err(|by| error(unknown(by)))?
            }
            (route, _) => route.is_some(),
        };
        if found {
            return Ok(None);
        }
        let refused = invalid(
            "decision_target_missing",
            "결정을 올릴 채널과 그 채널의 카테고리가 있어야 합니다.",
        );
        Err(error(refused.with_context("decision_agent", agent)))
    }
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
struct ProjectWorkspace {
    id: String,
    name: String,
    order: usize,
    project_count: i64,
    decision_agent: Option<String>,
    nodes: Vec<String>,
    worktree_dirs: BTreeMap<String, String>,
    tools: Vec<String>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectWorkspacesResponse {
    workspaces: Vec<ProjectWorkspace>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectListResponse {
    projects: Vec<ProjectCard>,
    next_cursor: Option<String>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectResponse {
    project: ProjectCard,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    local_repo_warning: Option<String>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectStopResponse {
    project: ProjectCard,
    cancel: Vec<uuid::Uuid>,
}

pub async fn workspaces(scope: Scope, headers: HeaderMap) -> AppResult<Response> {
    let counts = board::workspace_counts(&scope.pool).await;
    let mut counts = counts.map_err(database_unavailable)?;
    let mut listed = Vec::new();
    for (id, by) in ordered(&scope.config.workspaces) {
        listed.push(ProjectWorkspace {
            id: id.clone(),
            name: by.name.clone(),
            order: listed.len(),
            project_count: counts.remove(id).unwrap_or_default(),
            decision_agent: Some(by.decision_agent.clone()),
            nodes: by.nodes.clone(),
            worktree_dirs: by.worktree_dirs.clone(),
            tools: by.regular_tools().into_keys().collect(),
        });
    }
    for (id, project_count) in counts {
        listed.push(ProjectWorkspace {
            name: id.clone(),
            id,
            order: listed.len(),
            project_count,
            decision_agent: None,
            nodes: Vec::new(),
            worktree_dirs: BTreeMap::new(),
            tools: Vec::new(),
        });
    }
    revalidated(&headers, ProjectWorkspacesResponse { workspaces: listed })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspacePatch {
    worktree_dirs: BTreeMap<String, Option<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorktreeDir {
    path: String,
}

async fn worktree_dir_refusal(path: String) -> Option<String> {
    let check = move || {
        let place = std::path::Path::new(&path);
        real_place(place)?;
        if mount_point(place) {
            return Err("디스크 맨 위 대신 그 안에 만든 폴더를 적어 주세요");
        }
        writable_place(place)
    };
    match tokio::task::spawn_blocking(check).await {
        Ok(checked) => checked.err().map(str::to_owned),
        Err(_) => Some("폴더를 확인하지 못했어요".into()),
    }
}

pub async fn worktree_dir(Query(asked): Query<WorktreeDir>) -> Json<Option<String>> {
    Json(worktree_dir_refusal(asked.path).await)
}

pub async fn patch_workspace(
    State(site): State<Site>,
    scope: Scope,
    _: Author,
    Path(id): Path<String>,
    body: Body<WorkspacePatch>,
) -> AppResult<Json<Value>> {
    let body = strict_body(body)?;
    let cluster = &scope.config.cluster;
    if cluster.enabled && cluster.role == crate::config::ClusterRole::Runner {
        let why = "작업 공간 설정은 허브 컴퓨터에서 바꿔 주세요.";
        return Err(error(conflict("workspace_on_hub", why)));
    }
    if !scope.config.workspaces.contains_key(&id) {
        return Err(error(missing("workspace", &id)));
    }
    let local = lasting_node_name(&site.node);
    let mut dirs = BTreeMap::new();
    for (node, dir) in body.worktree_dirs {
        let here = node == site.node || node == local;
        if let Some(path) = &dir {
            let refusal = if here {
                worktree_dir_refusal(path.clone()).await
            } else {
                let asked = reqwest::Url::parse_with_params("http://node", [("path", path)])
                    .map_err(|_| AppError::internal("worktree directory check"))?;
                let query = asked.query().unwrap_or_default();
                let asked = format!("/api/project-worktree-dir?{query}");
                forward_receipt(&scope.pool, &node, &asked)
                    .await
                    .unwrap_or_else(|_| {
                        Some("컴퓨터에 물어보지 못했어요. 이름과 연결을 확인해 주세요".into())
                    })
            };
            if let Some(why) = refusal {
                let refused = invalid("worktree_dir_unusable", format!("{node}: {why}"));
                return Err(error(refused.with_context("node", &node)));
            }
        }
        dirs.insert(if here { local.clone() } else { node }, dir);
    }
    let workspace = id.clone();
    let saved = tokio::task::spawn_blocking(move || save_worktree_dirs(&workspace, dirs))
        .await
        .map_err(|failed| AppError::internal(failed.to_string()))?
        .map_err(AppError::internal)?;
    if !saved {
        return Err(error(missing("workspace", &id)));
    }
    let config = crate::config::snapshot().unwrap_or(scope.config);
    let dirs = config.workspaces.get(&id).map(|by| &by.worktree_dirs);
    Ok(Json(json!({"id": id, "worktree_dirs": dirs})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wanted {
    workspace_id: Option<String>,
    status: Option<ProjectStatus>,
    #[serde(default = "default_limit")]
    limit: i64,
    cursor: Option<String>,
}

pub async fn list(scope: Scope, headers: HeaderMap, query: Asked<Wanted>) -> AppResult<Response> {
    let query = strict_query(query)?;
    let limit = page_limit(query.limit)?;
    let within = json!([query.workspace_id, query.status]);
    let before: Option<(DateTime<Utc>, String)> =
        cursor_position(&within, query.cursor.as_deref())?;
    let by = ProjectFilter {
        id: None,
        workspace: query.workspace_id.as_deref(),
        status: query.status,
    };
    let mut tx = scope.snapshot().await?;
    let minutes = scope.sync_minutes();
    let page = board::projects(&mut tx, by, before, query.limit + 1, minutes).await;
    let mut projects = page.map_err(database_unavailable)?;
    let at = |last: &ProjectCard| json!([last.created_at, last.id]);
    let next_cursor = next_cursor(&mut projects, limit, &within, at);
    let page = ProjectListResponse {
        projects,
        next_cursor,
    };
    revalidated(&headers, page)
}

pub async fn get(scope: Scope, headers: HeaderMap, Path(id): Path<String>) -> AppResult<Response> {
    revalidated(&headers, scope.response(&id, None).await?)
}

pub async fn status(scope: Scope, Path(name): Path<String>) -> AppResult<Json<Value>> {
    let mut tx = scope.snapshot().await?;
    json_result(board::status(&mut tx, &name).await)
}

pub async fn sync(scope: Scope, Path(id): Path<String>) -> AppResult<Reply> {
    let project = scope.project(&id).await?;
    if project.status == ProjectStatus::Archived {
        let rule = "보관한 프로젝트는 동기화하지 않습니다.";
        return Err(error(conflict("project_archived", rule)));
    }
    scope.sync(&project);
    Ok((StatusCode::ACCEPTED, Json(json!({"accepted": true}))))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    project: ProjectInput,
    pipeline: Option<Value>,
    pipeline_from: Option<String>,
}

pub async fn create(
    scope: Scope,
    Author(actor, _): Author,
    body: Body<Create>,
) -> AppResult<(StatusCode, Json<ProjectResponse>)> {
    let body = strict_body(body)?;
    let draft = match (body.pipeline, body.pipeline_from) {
        (Some(source), None) => {
            let consumer = (&*body.project.id, &*body.project.owner_user_id);
            pipelines::expand(&mut *scope.conn().await?, consumer, &source, Vec::new())
                .await
                .map_err(error)?
        }
        (None, Some(from)) => current(&scope, &from).await?.0.into(),
        _ => {
            let rule = "pipeline과 pipeline_from 가운데 하나만 적으세요.";
            return Err(error(invalid("pipeline_missing", rule)));
        }
    };
    let workspace = &body.project.workspace_id;
    if !scope.config.workspaces.contains_key(workspace) {
        let refused = invalid("workspace_not_found", "등록한 워크스페이스가 아닙니다.");
        return Err(error(refused.with_context("workspace_id", workspace)));
    }
    scope.check(workspace, &draft.definition).await?;
    let agent = body.project.decision_agent.as_deref();
    let parent = scope
        .asks(workspace, agent, body.project.owner_channel_id.as_deref())
        .await?;
    let project = projects::create(
        &scope.pool,
        &body.project,
        parent,
        draft,
        &actor,
        &scope.config.workspaces,
    )
    .await;
    let project = project.map_err(error)?;
    if project.umbrella_issue.is_some() {
        scope.sync(&project);
    }
    Ok((
        StatusCode::CREATED,
        Json(scope.response(&project.id, project.repo).await?),
    ))
}

#[derive(Deserialize)]
pub struct Patch {
    expected_revision: i64,
    #[serde(flatten)]
    fields: Map<String, Value>,
}

pub async fn patch(
    scope: Scope,
    Author(actor, agent): Author,
    Path(id): Path<String>,
    body: Body<Patch>,
) -> AppResult<Json<ProjectResponse>> {
    let body = strict_body(body)?;
    let starting = body.fields.get("status") == Some(&json!("active"));
    let moved = ["repo", "umbrella_issue"].map(|field| body.fields.contains_key(field));
    let parent = if body.fields.contains_key("decision_agent")
        || body.fields.contains_key("owner_channel_id")
    {
        let project = scope.project(&id).await?;
        let agent = body
            .fields
            .get("decision_agent")
            .map(Value::as_str)
            .unwrap_or(project.decision_agent.as_deref());
        let selected = body
            .fields
            .get("owner_channel_id")
            .map(Value::as_str)
            .unwrap_or(project.owner_channel_id.as_deref());
        scope.asks(&project.workspace_id, agent, selected).await?
    } else {
        None
    };
    let expected = body.expected_revision;
    let project = projects::patch(
        &scope.pool,
        &id,
        expected,
        body.fields,
        parent,
        (&actor, agent),
        &scope.config.workspaces,
    )
    .await;
    let project = project.map_err(error)?;
    if moved.contains(&true) && project.umbrella_issue.is_some() {
        scope.sync(&project);
    }
    let repo = project.repo.filter(|_| starting);
    Ok(Json(scope.response(&id, repo).await?))
}

async fn current(scope: &Scope, id: &str) -> AppResult<(pipelines::Revision, Project)> {
    let project = scope.project(id).await?;
    let current = pipelines::get(&mut *scope.conn().await?, id, project.pipeline_revision).await;
    Ok((current.map_err(error)?, project))
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct PipelineResponse {
    pipeline: pipelines::Revision,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    options: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    updates: Option<Vec<pipelines::UseUpdate>>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct PipelineRevisionsResponse {
    revisions: Vec<pipelines::Revision>,
}

pub async fn pipeline(scope: Scope, Path(id): Path<String>) -> AppResult<Json<PipelineResponse>> {
    let (mut pipeline, project) = current(&scope, &id).await?;
    let owner = &project.owner_user_id;
    let mut conn = scope.conn().await?;
    let updates = pipelines::updates(&mut conn, &pipeline, owner).await;
    let updates = Some(updates.map_err(error)?).filter(|updates| !updates.is_empty());
    let veiled = pipelines::veil(&mut conn, std::slice::from_mut(&mut pipeline)).await;
    veiled.map_err(error)?;
    drop(conn);
    let saved = pipelines::candidates(&scope.pool, &id).await;
    let saved = saved.map_err(error)?;
    let Some(ws) = scope.config.workspaces.get(&project.workspace_id) else {
        return Ok(Json(PipelineResponse {
            pipeline,
            options: None,
            updates,
        }));
    };
    let threads = agent_threads(&scope, &saved).await?;
    let options = Some(pipeline_options::list(
        &ws.regular_tools(),
        &pipeline.definition,
        &threads,
        false,
    ));
    Ok(Json(PipelineResponse {
        pipeline,
        options,
        updates,
    }))
}

async fn agent_threads(scope: &Scope, saved: &[Value]) -> AppResult<Vec<Value>> {
    let agents = crate::db::agents::load_all_agent_channel_bindings_pg(&scope.pool).await;
    let mut threads = Vec::new();
    for (agent, bindings) in agents.map_err(error)? {
        let channels = AgentProviderChannels::from(bindings);
        for kind in channels.owner_providers() {
            let provider = kind.as_str();
            let Ok((_, parent)) = registered_parent(&channels, &agent, Some(provider)) else {
                continue;
            };
            if scope.config.secretary_scope(parent, Some(&agent)).is_some() {
                continue;
            }
            threads.push(json!({"agent": agent, "provider": provider}));
            let same = |by: &&Value| {
                by["lane"].is_null() && by["agent"] == *agent && by["provider"] == provider
            };
            threads.extend(saved.iter().filter(same).cloned());
        }
    }
    Ok(threads)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftGoal {
    workspace_id: String,
    project_id: Option<String>,
    expected_revision: Option<i64>,
    goal: String,
}

pub async fn generate_draft(
    axum::extract::State(site): axum::extract::State<Site>,
    scope: Scope,
    Extension(origin): Extension<OriginRule>,
    headers: HeaderMap,
    body: Body<DraftGoal>,
) -> AppResult<Response> {
    use crate::services::project_engine::rules;
    let user = super::request_actor::require_connected(&site.dashboard, &headers, false).await?;
    same_origin(&origin, &headers)?;
    let actor = &user.user.user_id;
    let body = strict_body(body)?;
    let ws = scope.workspace(&body.workspace_id)?;
    let goal = body.goal.trim();
    if goal.is_empty() || goal.chars().count() > 2000 {
        return Err(error(invalid(
            "draft_goal",
            "목표를 1~2,000자로 적어 주세요.",
        )));
    }
    static DRAFT_SEATS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let _seat = DRAFT_SEATS
        .try_acquire()
        .map_err(|_| error(conflict("draft_busy", "다른 초안을 만드는 중이에요.")))?;
    let mut who = ws.decision_agent.clone();
    let base = body.project_id.as_deref().zip(body.expected_revision);
    let mut definition = Value::Null;
    let mut saved = Vec::new();
    let confirm = |p: &Project, rev: i64| -> AppResult<()> {
        if p.private && p.owner_user_id != actor.as_str() && !user.is_owner {
            return Err(AppError::new(
                StatusCode::FORBIDDEN,
                ErrorCode::Policy,
                "이 프로젝트의 초안을 요청할 수 없어요.",
            ));
        }
        if p.workspace_id != body.workspace_id || p.pipeline_revision != rev {
            return Err(error(conflict(
                "pipeline_revision_conflict",
                "그사이 단계가 바뀌었어요.",
            )));
        }
        Ok(())
    };
    if let Some((id, rev)) = base {
        let p = scope.project(id).await?;
        confirm(&p, rev)?;
        who = crate::services::project_engine::decision::asker(&scope.config, &p).to_owned();
        definition = pipelines::get(&mut *scope.conn().await?, id, rev)
            .await
            .map_err(error)?
            .definition;
        scope
            .save_definition(id, (rev, true), &definition, actor, "초안")
            .await?;
        saved = pipelines::candidates(&scope.pool, id)
            .await
            .map_err(error)?;
    } else if body.project_id.is_some() || body.expected_revision.is_some() {
        return Err(error(invalid(
            "draft_base",
            "프로젝트와 정의 판을 함께 지정해 주세요.",
        )));
    }
    let threads = agent_threads(&scope, &saved).await?;
    let tools = ws.regular_tools();
    let tools = tools
        .iter()
        .map(|(id, t)| json!({"id":id, "measures":t.measures,"fail_classes":t.fail_classes}));
    let tools: Vec<_> = tools.collect();
    let data = json!({"goal":goal, "definition":definition, "agents":threads, "tools":tools});
    if data.to_string().len() > 128 * 1024 {
        return Err(error(invalid("draft_size", "정의와 목록이 너무 커요.")));
    }
    let bots = scope
        .bots
        .as_deref()
        .ok_or_else(|| error(conflict("draft_agent_offline", "담당이 연결되지 않았어요.")))?;
    let proposed = rules::draft(&scope.pool, bots, &who, &body.workspace_id, base, data).await;
    if let Some((id, rev)) = base {
        confirm(&scope.project(id).await?, rev)?;
    }
    let proposed = proposed.map_err(error)?;
    if !pipeline_options::bounded_draft(&proposed) {
        return Err(error(invalid(
            "pipeline_draft",
            "단계는 30개 이내로 적고 역할 목록을 확인해 주세요.",
        )));
    }
    scope.check(&body.workspace_id, &proposed).await?;
    if let Some((id, rev)) = base {
        scope
            .save_definition(id, (rev, true), &proposed, actor, "초안")
            .await?;
    }
    let options = pipeline_options::list(&ws.regular_tools(), &proposed, &threads, true);
    Ok(user.answer(Json(
        json!({"definition":proposed,"options":options,"revision":body.expected_revision}),
    )))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftOptions {
    workspace_id: String,
    definition: Value,
}

pub async fn draft_options(
    scope: Scope,
    _: Author,
    body: Body<DraftOptions>,
) -> AppResult<Json<Value>> {
    let body = strict_body(body)?;
    let ws = scope.workspace(&body.workspace_id)?;
    let source = &body.definition;
    if !pipeline_options::bounded_draft(source) {
        return Err(error(invalid(
            "pipeline_draft",
            "편집할 단계와 역할을 확인해 주세요.",
        )));
    }
    let threads = agent_threads(&scope, &[]).await?;
    Ok(Json(pipeline_options::list(
        &ws.regular_tools(),
        source,
        &threads,
        true,
    )))
}

pub async fn revisions(
    scope: Scope,
    Path(id): Path<String>,
) -> AppResult<Json<PipelineRevisionsResponse>> {
    let revisions = pipelines::history(&scope.pool, &id).await;
    json_result(revisions.map(|revisions| PipelineRevisionsResponse { revisions }))
}

pub async fn revision(
    scope: Scope,
    Path((id, n)): Path<(String, i64)>,
) -> AppResult<Json<PipelineResponse>> {
    let mut conn = scope.conn().await?;
    let mut pipeline = pipelines::get(&mut conn, &id, n).await.map_err(error)?;
    let veiled = pipelines::veil(&mut conn, std::slice::from_mut(&mut pipeline)).await;
    json_result(veiled.map(|()| PipelineResponse {
        pipeline,
        options: None,
        updates: None,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Save {
    definition: Value,
    expected_revision: i64,
    reason: String,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    detach: Vec<String>,
}

pub async fn save(
    scope: Scope,
    Author(actor, _): Author,
    Path(id): Path<String>,
    body: Body<Save>,
) -> AppResult<Json<pipelines::Saved>> {
    let body = strict_body(body)?;
    let project = scope.project(&id).await?;
    let consumer = (&*project.id, &*project.owner_user_id);
    let mut conn = scope.conn().await?;
    let draft = pipelines::expand(&mut conn, consumer, &body.definition, body.detach).await;
    drop(conn);
    let draft = draft.map_err(error)?;
    scope
        .check(&project.workspace_id, &draft.definition)
        .await?;
    let reason = explained(&body.reason)?;
    let wanted = (body.expected_revision, body.dry_run);
    scope
        .save_definition(&id, wanted, draft, &actor, reason)
        .await
        .map(Json)
}

fn explained(reason: &str) -> AppResult<&str> {
    trimmed_nonempty(Some(reason))
        .ok_or_else(|| error(invalid("reason_missing", "이유를 적으세요.")))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stop {
    mode: StopMode,
    reason: String,
    expected_control_epoch: Option<i64>,
    expected_pipeline_revision: Option<i64>,
    expected_revision: Option<i64>,
}

pub async fn stop(
    scope: Scope,
    Author(actor, _): Author,
    Path(id): Path<String>,
    body: Body<Stop>,
) -> AppResult<Json<ProjectStopResponse>> {
    let body = strict_body(body)?;
    explained(&body.reason)?;
    let command = Command {
        reason: body.reason,
        expected_control_epoch: body.expected_control_epoch,
        expected_pipeline_revision: body.expected_pipeline_revision,
        expected_revision: body.expected_revision,
    };
    let workspaces = &scope.config.workspaces;
    let stopped = control::stop(&scope.pool, workspaces, &id, body.mode, &actor, command).await;
    let (_, cancel) = stopped.map_err(error)?;
    let project = scope.card(&id).await?;
    Ok(Json(ProjectStopResponse { project, cancel }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reason {
    pub reason: String,
}

pub async fn resume(
    scope: Scope,
    Author(actor, _): Author,
    Path(id): Path<String>,
    body: Body<Command>,
) -> AppResult<Json<ProjectResponse>> {
    let body = strict_body(body)?;
    explained(&body.reason)?;
    let resumed = control::resume(&scope.pool, &id, &actor, body).await;
    let project = resumed.map_err(error)?;
    Ok(Json(scope.response(&id, project.repo).await?))
}
