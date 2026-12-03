//! Release notes (#8602): the daily generator PUTs one issue (a period, a title and its A2UI
//! messages and data model); the dashboard lists and reads them. Storage is the shared PG table
//! `release_notes`, one row per period. An issue lives 7 days after its last write: PUT deletes
//! the expired rows and every read hides them, so no background job is needed.

use axum::{
    Json,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use super::AppState;
use crate::error::{AppError, AppResult, ErrorCode};

/// The whole PUT body, A2UI messages included, must fit in this many bytes.
pub const BODY_LIMIT_BYTES: usize = 1024 * 1024;

/// An issue untouched for longer than this is deleted on PUT and hidden from reads.
const RETENTION_DAYS: i32 = 7;

#[derive(Deserialize)]
pub struct PutReleaseNote {
    pub period_start: String,
    pub period_end: String,
    pub title: String,
    pub messages: Value,
    pub data_model: Value,
}

type Summary = (
    i64,
    NaiveDate,
    NaiveDate,
    String,
    DateTime<Utc>,
    DateTime<Utc>,
);

fn summary_json(row: &Summary) -> Value {
    let (id, start, end, title, created_at, updated_at) = row;
    json!({
        "id": id,
        "period_start": start.format("%Y-%m-%d").to_string(),
        "period_end": end.format("%Y-%m-%d").to_string(),
        "title": title,
        "created_at": created_at,
        "updated_at": updated_at,
    })
}

fn pool(state: &AppState) -> AppResult<&sqlx::PgPool> {
    state.pg_pool_ref().ok_or_else(|| {
        AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Database,
            "canonical PostgreSQL pool unavailable",
        )
    })
}

fn database(error: sqlx::Error) -> AppError {
    tracing::error!(%error, "release notes database operation failed");
    AppError::internal("release notes database operation failed").with_code(ErrorCode::Database)
}

fn parse_date(field: &str, value: &str) -> AppResult<NaiveDate> {
    // chrono accepts short and space-padded fields, so only a canonical round trip passes.
    let parsed = NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .ok()
        .filter(|date| date.format("%Y-%m-%d").to_string() == value);
    parsed.ok_or_else(|| AppError::bad_request(format!("{field} must be a YYYY-MM-DD date")))
}

/// The one entry check: the body size, the JSON shape, the dates and their order. The A2UI
/// content itself is the renderer's concern and is stored as given.
fn validate(
    body: Result<Json<PutReleaseNote>, JsonRejection>,
) -> AppResult<(PutReleaseNote, NaiveDate, NaiveDate)> {
    let body = match body {
        Ok(Json(body)) => body,
        Err(rejection) if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return Err(AppError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                ErrorCode::Validation,
                format!("release note body exceeds the {BODY_LIMIT_BYTES} byte limit"),
            )
            .with_context("limit_bytes", BODY_LIMIT_BYTES));
        }
        Err(rejection) => return Err(AppError::bad_request(rejection.body_text())),
    };
    let start = parse_date("period_start", &body.period_start)?;
    let end = parse_date("period_end", &body.period_end)?;
    if start > end {
        return Err(AppError::bad_request(
            "period_start must not be after period_end",
        ));
    }
    if body.title.trim().is_empty() {
        return Err(AppError::bad_request("title must not be empty"));
    }
    if !body.messages.is_array() {
        return Err(AppError::bad_request("messages must be an array"));
    }
    if !body.data_model.is_object() {
        return Err(AppError::bad_request("data_model must be an object"));
    }
    Ok((body, start, end))
}

/// `PUT /api/release-notes` — stores one issue; the same period replaces the stored issue.
pub async fn put(
    State(state): State<AppState>,
    body: Result<Json<PutReleaseNote>, JsonRejection>,
) -> AppResult<Json<Value>> {
    let (body, start, end) = validate(body)?;
    let mut tx = pool(&state)?.begin().await.map_err(database)?;
    let expired = sqlx::query(
        "DELETE FROM release_notes WHERE updated_at < NOW() - make_interval(days => $1)",
    )
    .bind(RETENTION_DAYS)
    .execute(&mut *tx)
    .await
    .map_err(database)?
    .rows_affected();
    let (id, start, end, title, created_at, updated_at, inserted): (
        i64,
        NaiveDate,
        NaiveDate,
        String,
        DateTime<Utc>,
        DateTime<Utc>,
        bool,
    ) = sqlx::query_as(
        "INSERT INTO release_notes (period_start, period_end, title, messages, data_model)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (period_start, period_end) DO UPDATE SET
             title = EXCLUDED.title, messages = EXCLUDED.messages,
             data_model = EXCLUDED.data_model, updated_at = NOW()
         RETURNING id, period_start, period_end, title, created_at, updated_at, xmax = 0",
    )
    .bind(start)
    .bind(end)
    .bind(&body.title)
    .bind(&body.messages)
    .bind(&body.data_model)
    .fetch_one(&mut *tx)
    .await
    .map_err(database)?;
    tx.commit().await.map_err(database)?;
    let mut response = summary_json(&(id, start, end, title, created_at, updated_at));
    response["replaced"] = (!inserted).into();
    response["expired_deleted"] = expired.into();
    Ok(Json(response))
}

/// `GET /api/release-notes` — summaries of the retained issues, newest period first.
pub async fn list(State(state): State<AppState>) -> AppResult<Json<Value>> {
    let rows: Vec<Summary> = sqlx::query_as(
        "SELECT id, period_start, period_end, title, created_at, updated_at
         FROM release_notes WHERE updated_at >= NOW() - make_interval(days => $1)
         ORDER BY period_end DESC, period_start DESC, id DESC",
    )
    .bind(RETENTION_DAYS)
    .fetch_all(pool(&state)?)
    .await
    .map_err(database)?;
    let notes: Vec<Value> = rows.iter().map(summary_json).collect();
    Ok(Json(json!({ "notes": notes })))
}

/// `GET /api/release-notes/{id}` — one retained issue in full; unknown or expired ids are 404.
pub async fn get(State(state): State<AppState>, Path(id): Path<String>) -> AppResult<Json<Value>> {
    let not_found = || AppError::not_found("release note not found");
    let id: i64 = id.trim().parse().map_err(|_| not_found())?;
    let row: Option<(
        i64,
        NaiveDate,
        NaiveDate,
        String,
        DateTime<Utc>,
        DateTime<Utc>,
        Value,
        Value,
    )> = sqlx::query_as(
        "SELECT id, period_start, period_end, title, created_at, updated_at, messages, data_model
             FROM release_notes
             WHERE id = $1 AND updated_at >= NOW() - make_interval(days => $2)",
    )
    .bind(id)
    .bind(RETENTION_DAYS)
    .fetch_optional(pool(&state)?)
    .await
    .map_err(database)?;
    let (id, start, end, title, created_at, updated_at, messages, data_model) =
        row.ok_or_else(not_found)?;
    let mut note = summary_json(&(id, start, end, title, created_at, updated_at));
    note["messages"] = messages;
    note["data_model"] = data_model;
    Ok(Json(note))
}

#[cfg(test)]
#[path = "release_notes_tests.rs"]
mod tests;
