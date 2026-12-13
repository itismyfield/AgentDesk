use std::sync::LazyLock;

use axum::{
    body::Bytes,
    extract::{Path, State, rejection::BytesRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::NaiveDate;
use regex::Regex;

use super::{AppState, RETENTION_DAYS, database, parse_date};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::discord::outbound::image_format;

pub const BODY_LIMIT_BYTES: usize = 2 * 1024 * 1024;

fn period_end(name: &str) -> AppResult<NaiveDate> {
    static NAME: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
        Regex::new(concat!(
            r"\A([0-9]{4}-[0-9]{2}-[0-9]{2})-[1-9][0-9]*-",
            r"[\p{L}\p{N}][\p{L}\p{N}\p{M}_ -]*\.[A-Za-z0-9]+\z"
        ))
    });
    let pattern = NAME
        .as_ref()
        .map_err(|_| AppError::internal("invalid release note asset pattern"))?;
    let fields = pattern
        .captures(name)
        .filter(|_| name.len() <= 2048)
        .ok_or_else(|| AppError::bad_request("invalid release note asset name"))?;
    parse_date("period_end", &fields[1])
}

fn image_type(headers: &HeaderMap, name: &str, bytes: &[u8]) -> AppResult<String> {
    let mut types = headers.get_all(header::CONTENT_TYPE).iter();
    let mime = types
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if types.next().is_some()
        || !matches!(mime.as_str(), "image/png" | "image/jpeg" | "image/webp")
        || !image_format::extension_matches(name, &mime)
        || image_format::check_bytes(&mime, bytes).is_err()
    {
        return Err(AppError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ErrorCode::Validation,
            "expected PNG, JPEG or WebP with matching Content-Type, extension and signature",
        ));
    }
    Ok(mime)
}

pub async fn put(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> AppResult<StatusCode> {
    let bytes = body.map_err(|error| {
        AppError::new(error.status(), ErrorCode::Validation, error.body_text())
            .with_context("limit_bytes", BODY_LIMIT_BYTES)
    })?;
    let end = period_end(&name)?;
    let mime = image_type(&headers, &name, &bytes)?;
    sqlx::query(
        "INSERT INTO release_note_assets (name, period_end, mime, content)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (name) DO UPDATE SET
             period_end = EXCLUDED.period_end, mime = EXCLUDED.mime, content = EXCLUDED.content",
    )
    .bind(&name)
    .bind(end)
    .bind(&mime)
    .bind(bytes.as_ref())
    .execute(state.require_pg_pool()?)
    .await
    .map_err(database)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn read(state: &AppState, name: &str) -> AppResult<Response> {
    period_end(name)?;
    let (mime, content): (String, Vec<u8>) = sqlx::query_as(
        "SELECT mime, content FROM release_note_assets
         WHERE name = $1 AND period_end >= CURRENT_DATE - $2::int",
    )
    .bind(name)
    .bind(RETENTION_DAYS)
    .fetch_optional(state.require_pg_pool()?)
    .await
    .map_err(database)?
    .ok_or_else(|| AppError::not_found("release note asset not found"))?;
    Ok(([(header::CONTENT_TYPE, mime)], content).into_response())
}

pub async fn get(State(state): State<AppState>, Path(name): Path<String>) -> Response {
    (
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        read(&state, &name).await,
    )
        .into_response()
}
