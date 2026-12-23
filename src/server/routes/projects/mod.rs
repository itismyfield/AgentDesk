pub(super) mod artifacts;
pub(super) mod items;
pub(super) mod runs;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequestParts, Path, Query};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::{Extension, Json};
use poise::serenity_prelude::ChannelId;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::PgPool;

use adk_discord::services::discord::session_runtime::resolve_channel_category;

use super::AppState;
use super::request_actor::{DashboardState, OriginRule, RequestActor, resolve, same_origin};
use super::respond::{Reply, ok, strict_body};
use crate::config::{Config, WorkspaceConfig};
use crate::db::projects::{
    self, ProjectInput, StopMode, conflict, control, evals, events, invalid, missing, pipelines,
};
use crate::domain::pipeline::{Catalog, Owner};
use crate::error::{AppError, AppResult};
use crate::services::discord::health::HealthRegistry;
use crate::services::routines::discord_port::RoutineBotHttpPort;
use crate::services::routines::provider_choice::{
    AgentProviderChannels, ProviderChoice, ProviderRouteError, channel_snowflake,
};

pub type Body<T> = Result<Json<T>, JsonRejection>;

pub struct Scope {
    pool: PgPool,
    config: Arc<Config>,
    bots: Option<Arc<HealthRegistry>>,
}

impl FromRequestParts<AppState> for Scope {
    type Rejection = AppError;

    async fn from_request_parts(_: &mut Parts, state: &AppState) -> AppResult<Self> {
        Ok(Self {
            pool: state.database_pool()?.clone(),
            config: crate::config::snapshot().unwrap_or_else(|| state.config.clone()),
            bots: state.health_registry.clone(),
        })
    }
}

pub struct Author(String);

impl FromRequestParts<AppState> for Author {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> AppResult<Self> {
        let owner = state.config.discord.owner_id;
        let dashboard = DashboardState::new(state.pg_pool.clone(), owner);
        match resolve(&dashboard, &parts.headers).await? {
            RequestActor::Agent(id) => Ok(Self(id)),
            RequestActor::User(user) => {
                let Extension(origin): Extension<OriginRule> =
                    Extension::from_request_parts(parts, state)
                        .await
                        .map_err(|error| AppError::internal(error.body_text()))?;
                same_origin(&origin, &parts.headers)?;
                Ok(Self(user.user.user_id))
            }
        }
    }
}

impl Scope {
    fn workspace(&self, id: &str) -> AppResult<&WorkspaceConfig> {
        let found = self.config.workspaces.get(id);
        found.ok_or_else(|| missing("workspace", id))
    }

    async fn channels(&self, agent: &str) -> AppResult<Option<AgentProviderChannels>> {
        match AgentProviderChannels::load(&self.pool, agent).await {
            Ok(channels) => Ok(Some(channels)),
            Err(ProviderRouteError::Database(error)) => Err(AppError::database(error)),
            Err(_) => Ok(None),
        }
    }

    async fn check(&self, workspace: &str, source: &Value) -> AppResult<()> {
        let tools = &self.workspace(workspace)?.tools;
        let definition = pipelines::parse(source)?;
        let mut threads = BTreeSet::new();
        for by in definition.roles.values().flatten() {
            let Some(agent) = &by.agent else {
                continue;
            };
            let choice = ProviderChoice {
                provider: Some(by.provider.clone()),
                ..ProviderChoice::default()
            };
            let channels = self.channels(agent).await?;
            if channels.is_some_and(|channels| channels.route(agent, &choice).is_ok()) {
                threads.insert((agent.clone(), by.provider.clone()));
            }
        }
        let threads = &threads;
        let problems = definition.check(&Catalog { tools, threads });
        match problems.is_empty() {
            true => Ok(()),
            false => Err(pipelines::refused(problems)),
        }
    }

    async fn asks(&self, workspace: &str, agent: Option<&str>) -> AppResult<()> {
        let agent = agent.unwrap_or(&self.workspace(workspace)?.decision_agent);
        let channels = self.channels(agent).await?;
        let route = channels.map(|by| by.route(agent, &ProviderChoice::default()));
        let route = route.and_then(Result::ok);
        let route = route.and_then(|by| Some((by.provider, channel_snowflake(&by.channel)?)));
        let found = match (&route, &self.bots) {
            (Some((provider, channel)), Some(bots)) => {
                let target = bots.input_target(provider.as_str(), *channel, false).await;
                let unknown = |error| conflict("decision_target_unknown", format!("{error}"));
                let target = target.map_err(unknown)?;
                let (http, channel) = (&target.owner_http, ChannelId::new(*channel));
                resolve_channel_category(http, None, channel)
                    .await
                    .1
                    .is_some()
            }
            (route, _) => route.is_some(),
        };
        if found {
            return Ok(());
        }
        let refused = invalid(
            "decision_target_missing",
            "결정을 올릴 채널과 그 채널의 카테고리가 있어야 합니다.",
        );
        Err(refused.with_context("decision_agent", agent))
    }
}

pub async fn workspaces(scope: Scope) -> Reply {
    let listed = scope.config.workspaces.iter().map(|(id, by)| {
        json!({
            "id": id, "name": by.name, "decision_agent": by.decision_agent, "nodes": by.nodes,
            "tools": by.tools.keys().collect::<Vec<_>>(),
        })
    });
    ok(json!({"workspaces": listed.collect::<Vec<_>>()}))
}

pub async fn tools(scope: Scope, Path(id): Path<String>) -> AppResult<Reply> {
    let tools = &scope.workspace(&id)?.tools;
    let resources = &scope.config.projects.resources;
    Ok(ok(json!({"tools": tools, "resources": resources})))
}

pub async fn list(scope: Scope) -> AppResult<Reply> {
    let listed = projects::list(&scope.pool).await?;
    Ok(ok(json!({"projects": listed})))
}

pub async fn get(scope: Scope, Path(id): Path<String>) -> AppResult<Reply> {
    let project = projects::find(&mut *scope.pool.acquire().await?, &id).await?;
    Ok(ok(json!({"project": project})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    project: ProjectInput,
    pipeline: Option<Value>,
    pipeline_from: Option<String>,
}

pub async fn create(scope: Scope, Author(actor): Author, body: Body<Create>) -> AppResult<Reply> {
    let body = strict_body(body)?;
    let definition = match (body.pipeline, body.pipeline_from) {
        (Some(definition), None) => definition,
        (None, Some(from)) => current(&scope, &from).await?.definition,
        _ => {
            let rule = "pipeline과 pipeline_from 가운데 하나만 적으세요.";
            return Err(invalid("pipeline_missing", rule));
        }
    };
    let workspace = &body.project.workspace_id;
    scope.check(workspace, &definition).await?;
    let agent = body.project.decision_agent.as_deref();
    scope.asks(workspace, agent).await?;
    let project = projects::create(&scope.pool, &body.project, &definition, &actor).await?;
    Ok((StatusCode::CREATED, Json(json!({"project": project}))))
}

#[derive(Deserialize)]
pub struct Patch {
    expected_revision: i64,
    #[serde(flatten)]
    fields: Map<String, Value>,
}

pub async fn patch(
    scope: Scope,
    Author(actor): Author,
    Path(id): Path<String>,
    body: Body<Patch>,
) -> AppResult<Reply> {
    let body = strict_body(body)?;
    if let Some(agent) = body.fields.get("decision_agent") {
        let project = projects::find(&mut *scope.pool.acquire().await?, &id).await?;
        scope.asks(&project.workspace_id, agent.as_str()).await?;
    }
    let expected = body.expected_revision;
    let project = projects::patch(&scope.pool, &id, expected, body.fields, &actor).await?;
    Ok(ok(json!({"project": project})))
}

async fn current(scope: &Scope, id: &str) -> AppResult<pipelines::Revision> {
    let mut conn = scope.pool.acquire().await?;
    let project = projects::find(&mut conn, id).await?;
    pipelines::get(&mut conn, id, project.pipeline_revision).await
}

pub async fn pipeline(scope: Scope, Path(id): Path<String>) -> AppResult<Reply> {
    Ok(ok(json!({"pipeline": current(&scope, &id).await?})))
}

pub async fn revisions(scope: Scope, Path(id): Path<String>) -> AppResult<Reply> {
    let listed = pipelines::history(&scope.pool, &id).await?;
    Ok(ok(json!({"revisions": listed})))
}

pub async fn revision(scope: Scope, Path((id, n)): Path<(String, i64)>) -> AppResult<Reply> {
    let found = pipelines::get(&mut *scope.pool.acquire().await?, &id, n).await?;
    Ok(ok(json!({"pipeline": found})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Save {
    definition: Value,
    expected_revision: i64,
    reason: String,
    #[serde(default)]
    dry_run: bool,
}

pub async fn save(
    scope: Scope,
    Author(actor): Author,
    Path(id): Path<String>,
    body: Body<Save>,
) -> AppResult<Reply> {
    let body = strict_body(body)?;
    let project = projects::find(&mut *scope.pool.acquire().await?, &id).await?;
    scope.check(&project.workspace_id, &body.definition).await?;
    if body.dry_run {
        let revision = project.pipeline_revision;
        return Ok(ok(json!({"dry_run": true, "revision": revision})));
    }
    let reason = explained(&body.reason)?;
    let (expected, definition) = (body.expected_revision, &body.definition);
    let saved = pipelines::save(&scope.pool, &id, expected, definition, &actor, reason).await?;
    Ok(ok(
        json!({"dry_run": false, "revision": saved.pipeline_revision}),
    ))
}

fn explained(reason: &str) -> AppResult<&str> {
    match reason.trim() {
        "" => Err(invalid("reason_missing", "이유를 적으세요.")),
        reason => Ok(reason),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stop {
    mode: StopMode,
    reason: String,
}

pub async fn stop(
    scope: Scope,
    Author(actor): Author,
    Path(id): Path<String>,
    body: Body<Stop>,
) -> AppResult<Reply> {
    let body = strict_body(body)?;
    let reason = explained(&body.reason)?;
    let workspaces = &scope.config.workspaces;
    let stopped = control::stop(&scope.pool, workspaces, &id, body.mode, &actor, reason).await?;
    Ok(ok(json!({"project": stopped.0, "cancel": stopped.1})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reason {
    pub reason: String,
}

pub async fn resume(
    scope: Scope,
    Author(actor): Author,
    Path(id): Path<String>,
    body: Body<Reason>,
) -> AppResult<Reply> {
    let body = strict_body(body)?;
    let reason = explained(&body.reason)?;
    let project = control::resume(&scope.pool, &id, &actor, reason).await?;
    Ok(ok(json!({"project": project})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Own {
    owner: Owner,
    reason: String,
}

pub async fn own(
    scope: Scope,
    Author(actor): Author,
    Path((id, stage)): Path<(String, String)>,
    body: Body<Own>,
) -> AppResult<Reply> {
    let body = strict_body(body)?;
    let reason = explained(&body.reason)?;
    let to = (&*stage, body.owner);
    if body.owner == Owner::Server {
        evals::proven(&scope.pool, &scope.config.projects.judge_eval, &id, &stage).await?;
    }
    let workspaces = &scope.config.workspaces;
    let project = control::own(&scope.pool, workspaces, &id, to, &actor, reason).await?;
    Ok(ok(json!({"project": project})))
}

#[derive(Deserialize)]
pub struct After {
    #[serde(default)]
    after: i64,
}

pub async fn shadow(
    scope: Scope,
    Path(id): Path<String>,
    Query(query): Query<After>,
) -> AppResult<Reply> {
    let listed = events::list(&scope.pool, &id, Some("would_start"), query.after).await?;
    Ok(ok(json!({"events": listed})))
}
