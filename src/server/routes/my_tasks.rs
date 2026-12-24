use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use super::domains::personal::{Site, revalidated};
use super::request_actor::{
    OriginRule, RequestActor, SignedIn, Unresolved, resolve, same_origin, signed_in,
};
use super::respond::{
    cursor_position, database_unavailable, default_limit, next_cursor, page_limit, refusal,
    strict_body, strict_query,
};
use crate::db::my_tasks::{self, DeviceList, Failure, Patch, Task, TaskFields};
use crate::error::{AppError, AppResult, ErrorCode};

fn owner_required() -> AppError {
    refusal(
        StatusCode::FORBIDDEN,
        ErrorCode::Policy,
        "owner_required",
        "only the integration owner may use reminders",
    )
}

fn disabled() -> AppError {
    refusal(
        StatusCode::UNPROCESSABLE_ENTITY,
        ErrorCode::Validation,
        "reminders_disabled",
        "reminders integration is disabled",
    )
}

fn owner(state: &Site, user: SignedIn) -> AppResult<SignedIn> {
    if user.is_owner
        && state
            .config
            .integrations
            .reminders
            .as_ref()
            .is_none_or(|cfg| cfg.owner_id == user.user.discord_user_id)
    {
        Ok(user)
    } else {
        Err(owner_required())
    }
}

async fn writer(state: &Site, origin: &OriginRule, headers: &HeaderMap) -> AppResult<SignedIn> {
    match resolve(&state.dashboard, headers).await {
        Ok(RequestActor::User(user)) => {
            let user = owner(state, *user)?;
            same_origin(origin, headers)?;
            Ok(user)
        }
        Ok(RequestActor::Agent(_)) | Err(Unresolved::Required) => Err(owner_required()),
        Err(error) => Err(error.into()),
    }
}

#[derive(Serialize)]
struct TaskPage {
    tasks: Vec<Task>,
    lists: Vec<DeviceList>,
    sources: Sources,
    next_cursor: Option<String>,
}

#[derive(Serialize)]
struct Sources {
    reminders: Source,
}

#[derive(Serialize)]
struct Source {
    status: &'static str,
    as_of: Option<DateTime<Utc>>,
    error: Option<SourceError>,
}

#[derive(Serialize)]
struct SourceError {
    reason: &'static str,
    message: &'static str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TasksQuery {
    completed: Option<bool>,
    list_id: Option<String>,
    #[serde(default = "default_limit")]
    limit: i64,
    cursor: Option<String>,
}

pub(super) async fn list(
    State(state): State<Site>,
    headers: HeaderMap,
    query: Result<Query<TasksQuery>, QueryRejection>,
) -> AppResult<Response> {
    let user = owner(
        &state,
        signed_in(&state.dashboard, &headers)
            .await?
            .ok_or_else(owner_required)?,
    )?;
    let args = strict_query(query)?;
    let limit = page_limit(args.limit)?;
    let scope = json!([user.user.discord_user_id, args.completed, args.list_id]);
    let after = cursor_position::<Uuid>(&scope, args.cursor.as_deref())?;
    let (mut tasks, lists, source) = if let Some(cfg) = state.config.integrations.reminders.as_ref()
    {
        let page = my_tasks::page(
            state.dashboard.pool()?,
            &user.user.discord_user_id,
            &cfg.worker_instance_id,
            args.completed,
            args.list_id.as_deref(),
            after,
            args.limit + 1,
        )
        .await
        .map_err(|_| database_unavailable("reminders storage unavailable"))?;
        let status = if page.fresh {
            "ok"
        } else if page.as_of.is_some() {
            "stale"
        } else {
            "unavailable"
        };
        let error = (!page.fresh).then_some(SourceError {
            reason: "reminders_unreachable",
            message: "reminders device unavailable",
        });
        (
            page.tasks,
            page.lists,
            Source {
                status,
                as_of: page.as_of,
                error,
            },
        )
    } else {
        (
            Vec::new(),
            Vec::new(),
            Source {
                status: "disabled",
                as_of: None,
                error: None,
            },
        )
    };
    let next_cursor = next_cursor(&mut tasks, limit, &scope, |row| json!(row.id));
    Ok(user.answer(revalidated(
        &headers,
        TaskPage {
            tasks,
            lists,
            sources: Sources { reminders: source },
            next_cursor,
        },
    )?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Create {
    list_id: String,
    title: String,
    #[serde(default)]
    notes: String,
    due_at: Option<DateTime<Utc>>,
    #[serde(default)]
    completed: bool,
    idempotency_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Update {
    expected_revision: i64,
    title: Option<String>,
    notes: Option<String>,
    list_id: Option<String>,
    #[serde(default, deserialize_with = "present_due")]
    due_at: Option<Option<DateTime<Utc>>>,
    completed: Option<bool>,
}

fn present_due<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Option<DateTime<Utc>>>, D::Error> {
    Option::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Delete {
    expected_revision: i64,
}

#[derive(Serialize)]
struct MutationResponse {
    task: Task,
}

fn mutation(result: my_tasks::Mutation) -> AppResult<impl IntoResponse> {
    let task = result.map_err(|failure| match failure {
        Failure::Missing => refusal(
            StatusCode::NOT_FOUND,
            ErrorCode::NotFound,
            "task_not_found",
            "task not found",
        ),
        Failure::MissingList => refusal(
            StatusCode::NOT_FOUND,
            ErrorCode::NotFound,
            "list_not_found",
            "reminders list not found",
        ),
        Failure::Conflict(current) => refusal(
            StatusCode::CONFLICT,
            ErrorCode::Conflict,
            "task_revision_conflict",
            "task revision conflict",
        )
        .with_context("current_revision", current),
        Failure::Idempotency => refusal(
            StatusCode::CONFLICT,
            ErrorCode::Conflict,
            "idempotency_conflict",
            "idempotency key already used",
        ),
        Failure::Pending => refusal(
            StatusCode::CONFLICT,
            ErrorCode::Conflict,
            "task_pending",
            "wait for the pending device command",
        ),
        Failure::Uncertain => refusal(
            StatusCode::CONFLICT,
            ErrorCode::Conflict,
            "device_identity_unconfirmed",
            "task has no verified device identity",
        ),
        Failure::Invalid => refusal(
            StatusCode::UNPROCESSABLE_ENTITY,
            ErrorCode::Validation,
            "invalid_task",
            "invalid task fields",
        ),
    })?;
    Ok((StatusCode::ACCEPTED, Json(MutationResponse { task })))
}

fn task_id(id: &str) -> AppResult<Uuid> {
    Uuid::parse_str(id).map_err(|_| {
        refusal(
            StatusCode::NOT_FOUND,
            ErrorCode::NotFound,
            "task_not_found",
            "task not found",
        )
    })
}

pub(super) async fn create(
    State(state): State<Site>,
    Extension(origin): Extension<OriginRule>,
    headers: HeaderMap,
    body: Result<Json<Create>, JsonRejection>,
) -> AppResult<Response> {
    let user = writer(&state, &origin, &headers).await?;
    state
        .config
        .integrations
        .reminders
        .as_ref()
        .ok_or_else(disabled)?;
    let body = strict_body(body)?;
    let fields = TaskFields {
        list_id: body.list_id,
        title: body.title,
        notes: body.notes,
        due_at: body.due_at,
        completed: body.completed,
    };
    let result = my_tasks::create(
        state.dashboard.pool()?,
        &user.user.discord_user_id,
        &user.user.user_id,
        &body.idempotency_key,
        fields,
    )
    .await
    .map_err(|_| database_unavailable("reminders storage unavailable"))?;
    Ok(user.answer(mutation(result)?))
}

pub(super) async fn update(
    State(state): State<Site>,
    Extension(origin): Extension<OriginRule>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<Update>, JsonRejection>,
) -> AppResult<Response> {
    let user = writer(&state, &origin, &headers).await?;
    state
        .config
        .integrations
        .reminders
        .as_ref()
        .ok_or_else(disabled)?;
    let input = strict_body(body)?;
    let patch = Patch {
        title: input.title,
        notes: input.notes,
        list_id: input.list_id,
        due_at: input.due_at,
        completed: input.completed,
    };
    let result = my_tasks::change(
        state.dashboard.pool()?,
        &user.user.discord_user_id,
        &user.user.user_id,
        task_id(&id)?,
        input.expected_revision,
        Some(patch),
    )
    .await
    .map_err(|_| database_unavailable("reminders storage unavailable"))?;
    Ok(user.answer(mutation(result)?))
}

pub(super) async fn remove(
    State(state): State<Site>,
    Extension(origin): Extension<OriginRule>,
    headers: HeaderMap,
    Path(id): Path<String>,
    query: Result<Query<Delete>, QueryRejection>,
) -> AppResult<Response> {
    let user = writer(&state, &origin, &headers).await?;
    state
        .config
        .integrations
        .reminders
        .as_ref()
        .ok_or_else(disabled)?;
    let input = strict_query(query)?;
    let result = my_tasks::change(
        state.dashboard.pool()?,
        &user.user.discord_user_id,
        &user.user.user_id,
        task_id(&id)?,
        input.expected_revision,
        None,
    )
    .await
    .map_err(|_| database_unavailable("reminders storage unavailable"))?;
    Ok(user.answer(mutation(result)?))
}
