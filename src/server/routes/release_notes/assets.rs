use std::sync::LazyLock;

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, FromRequest, Path, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::NaiveDate;
use regex::Regex;

use super::{AppState, database, parse_date};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::discord::outbound::image_format;

mod video;

const IMAGE_LIMIT: usize = 2 * 1024 * 1024;
const VIDEO_LIMIT: usize = 16 * 1024 * 1024;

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

fn unsupported() -> AppError {
    AppError::new(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ErrorCode::Validation,
        "expected PNG, JPEG, WebP, MP4 or WebM with matching Content-Type, extension and container",
    )
}

fn media_type(headers: &HeaderMap, name: &str) -> AppResult<(String, usize)> {
    let mut types = headers.get_all(header::CONTENT_TYPE).iter();
    let mime = types
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if types.next().is_some() {
        return Err(unsupported());
    }
    let ext = name
        .rsplit_once('.')
        .map(|(_, ext)| ext)
        .unwrap_or_default();
    let limit = match mime.as_str() {
        "image/png" | "image/jpeg" | "image/webp"
            if image_format::extension_matches(name, &mime) =>
        {
            IMAGE_LIMIT
        }
        "video/mp4" if ext.eq_ignore_ascii_case("mp4") => VIDEO_LIMIT,
        "video/webm" if ext.eq_ignore_ascii_case("webm") => VIDEO_LIMIT,
        _ => return Err(unsupported()),
    };
    Ok((mime, limit))
}

pub async fn put(
    State(state): State<AppState>,
    Path(name): Path<String>,
    mut request: Request,
) -> AppResult<StatusCode> {
    let end = period_end(&name)?;
    let (mime, limit) = media_type(request.headers(), &name)?;
    DefaultBodyLimit::max(limit).apply(&mut request);
    let bytes = Bytes::from_request(request, &state)
        .await
        .map_err(|error| {
            AppError::new(error.status(), ErrorCode::Validation, error.body_text())
                .with_context("limit_bytes", limit)
        })?;
    let valid = match mime.as_str() {
        "video/mp4" => video::mp4(&bytes),
        "video/webm" => video::webm(&bytes),
        _ => image_format::check_bytes(&mime, &bytes).is_ok(),
    };
    if !valid {
        return Err(unsupported());
    }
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

fn number(value: &str) -> Option<i32> {
    (!value.is_empty() && value.bytes().all(|v| v.is_ascii_digit()))
        .then(|| value.parse().unwrap_or(i32::MAX))
}

fn byte_window(spec: &str) -> Option<(i32, i32)> {
    let (from, to) = spec.split_once('-')?;
    if from.is_empty() {
        return number(to).filter(|n| *n > 0).map(|n| (-n, i32::MAX));
    }
    let start = number(from)?;
    let end = if to.is_empty() {
        i32::MAX
    } else {
        number(to)?.saturating_add(1)
    };
    Some((start, end))
}

fn requested_range(headers: &HeaderMap) -> Option<(i32, i32)> {
    if headers.contains_key(header::IF_RANGE) {
        return None;
    }
    let mut ranges = headers.get_all(header::RANGE).iter();
    let field = ranges.next()?;
    let (unit, value) = field.to_str().ok()?.split_once('=')?;
    if ranges.next().is_some() || !unit.eq_ignore_ascii_case("bytes") || value.contains(',') {
        return None;
    }
    Some(byte_window(value).unwrap_or((0, 0)))
}

async fn read(
    state: &AppState,
    name: &str,
    headers: &HeaderMap,
    head: bool,
) -> AppResult<Response> {
    period_end(name)?;
    let range = if head { None } else { requested_range(headers) };
    let (start, end) = range.unwrap_or((0, i32::MAX));
    let (mime, size, lo, content): (String, i32, i32, Vec<u8>) = sqlx::query_as(
        "WITH asset AS (
            SELECT mime, content, octet_length(content) AS n FROM release_note_assets WHERE name = $1
         ), bounds AS (
            SELECT *, CASE WHEN $2::int < 0 THEN greatest(0, n + $2) ELSE least($2, n) END AS lo
            FROM asset
         )
         SELECT mime, n, lo, CASE WHEN $5::boolean THEN ''::bytea WHEN $4 AND mime LIKE 'video/%'
             THEN substr(content, lo + 1, greatest(0, least($3::int, n) - lo))
             ELSE content END FROM bounds",
    )
    .bind(name)
    .bind(start)
    .bind(end)
    .bind(range.is_some())
    .bind(head)
    .fetch_optional(state.require_pg_pool()?)
    .await
    .map_err(database)?
    .ok_or_else(|| AppError::not_found("release note asset not found"))?;
    let video = mime.starts_with("video/");
    let length = if head { size as usize } else { content.len() };
    let mut response = ([(header::CONTENT_TYPE, mime)], content).into_response();
    if video || head {
        response
            .headers_mut()
            .insert(header::CONTENT_LENGTH, length.into());
    }
    if video {
        let values = response.headers_mut();
        values.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        values.insert(
            header::CONTENT_ENCODING,
            HeaderValue::from_static("identity"),
        );
        if range.is_some() {
            let (status, detail) = if length == 0 {
                (StatusCode::RANGE_NOT_SATISFIABLE, format!("bytes */{size}"))
            } else {
                (
                    StatusCode::PARTIAL_CONTENT,
                    format!("bytes {lo}-{}/{size}", i64::from(lo) + length as i64 - 1),
                )
            };
            values.insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&detail)
                    .map_err(|_| AppError::internal("invalid content range"))?,
            );
            *response.status_mut() = status;
        }
    }
    Ok(response)
}

pub async fn get(
    State(state): State<AppState>,
    Path(name): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    (
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        read(&state, &name, &headers, method == Method::HEAD).await,
    )
        .into_response()
}
