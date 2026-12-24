use axum::{
    Json,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::StatusCode,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use super::AppState;
use crate::error::{AppError, AppResult, ErrorCode};

pub(super) mod assets;

/// The whole PUT body, A2UI messages included, must fit in this many bytes.
pub const BODY_LIMIT_BYTES: usize = 1024 * 1024;

const DEFAULT_PAGE_LIMIT: i64 = 50;
const MAX_PAGE_LIMIT: i64 = 200;

#[derive(Deserialize)]
pub struct ListQuery {
    limit: Option<i64>,
    cursor: Option<String>,
}

#[derive(Deserialize)]
pub struct PutReleaseNote {
    pub period_start: String,
    pub period_end: String,
    pub title: String,
    pub messages: Value,
    pub data_model: Value,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize, sqlx::FromRow)]
struct ReleaseNoteSummary {
    id: i64,
    period_start: NaiveDate,
    period_end: NaiveDate,
    title: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub struct ReleaseNoteList {
    notes: Vec<ReleaseNoteSummary>,
    next_cursor: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize, sqlx::FromRow)]
pub struct ReleaseNote {
    #[serde(flatten)]
    #[sqlx(flatten)]
    summary: ReleaseNoteSummary,
    messages: Value,
    data_model: Value,
}

fn database(error: sqlx::Error) -> AppError {
    tracing::error!(%error, "release notes database operation failed");
    AppError::database("release notes database operation failed")
}

fn parse_date(field: &str, value: &str) -> AppResult<NaiveDate> {
    // chrono accepts short, space-padded and signed extended-year fields: 10 bytes that round-trip.
    let parsed = NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .ok()
        .filter(|date| value.len() == 10 && date.format("%Y-%m-%d").to_string() == value);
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
    .fetch_one(state.require_pg_pool()?)
    .await
    .map_err(database)?;
    let mut response = json!(ReleaseNoteSummary {
        id,
        period_start: start,
        period_end: end,
        title,
        created_at,
        updated_at
    });
    response["replaced"] = (!inserted).into();
    response["expired_deleted"] = 0.into();
    Ok(Json(response))
}

fn parse_cursor(cursor: &str) -> AppResult<(NaiveDate, NaiveDate)> {
    cursor
        .split_once('_')
        .and_then(|(end, start)| {
            let end = parse_date("cursor", end).ok()?;
            Some((end, parse_date("cursor", start).ok()?))
        })
        .ok_or_else(|| {
            AppError::bad_request("invalid cursor; reload from the first page")
                .with_context("reason", "invalid_cursor")
        })
}

pub async fn list(
    State(state): State<AppState>,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> AppResult<Json<ReleaseNoteList>> {
    let Query(query) = query.map_err(|error| AppError::bad_request(error.body_text()))?;
    let limit = query
        .limit
        .unwrap_or(DEFAULT_PAGE_LIMIT)
        .clamp(1, MAX_PAGE_LIMIT);
    let (before_end, before_start) = query
        .cursor
        .as_deref()
        .map(parse_cursor)
        .transpose()?
        .unzip();
    let mut notes: Vec<ReleaseNoteSummary> = sqlx::query_as(
        "SELECT id, period_start, period_end, title, created_at, updated_at
         FROM release_notes
         WHERE $1::date IS NULL OR (period_end, period_start) < ($1::date, $2::date)
         ORDER BY period_end DESC, period_start DESC LIMIT $3",
    )
    .bind(before_end)
    .bind(before_start)
    .bind(limit + 1)
    .fetch_all(state.require_pg_pool()?)
    .await
    .map_err(database)?;
    let more = notes.len() as i64 > limit;
    notes.truncate(limit as usize);
    let next_cursor = notes
        .last()
        .filter(|_| more)
        .map(|note| format!("{}_{}", note.period_end, note.period_start));
    Ok(Json(ReleaseNoteList { notes, next_cursor }))
}

pub async fn get(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<Json<ReleaseNote>> {
    let not_found = || AppError::not_found("release note not found");
    let id: i64 = id.trim().parse().map_err(|_| not_found())?;
    let row: Option<ReleaseNote> = sqlx::query_as(
        "SELECT id, period_start, period_end, title, created_at, updated_at, messages, data_model
             FROM release_notes
             WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(state.require_pg_pool()?)
    .await
    .map_err(database)?;
    Ok(Json(row.ok_or_else(not_found)?))
}

#[cfg(test)]
mod tests {
    // HTTP contract of `/api/release-notes` against a throwaway PG database.

    use super::*;
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Method, Request, header},
    };
    use chrono::Days;
    use std::sync::Arc;
    use tower::ServiceExt;

    const TOKEN: &str = "release-notes-test-token";

    fn app(pool: Option<sqlx::PgPool>) -> Router {
        let mut config = crate::config::Config::default();
        config.server.auth_token = Some(TOKEN.into());
        let broadcast_tx = crate::eventbus::new_broadcast();
        let state = AppState {
            pg_pool: pool,
            config: Arc::new(config),
            batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
            broadcast_tx,
            health_registry: None,
            cluster_instance_id: None,
        };
        super::super::domains::admin::router(state.clone()).with_state(state)
    }

    async fn send(
        app: &Router,
        method: Method,
        path: &str,
        body: Option<String>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
        if body.is_some() {
            request = request.header(header::CONTENT_TYPE, "application/json");
        }
        let body = body.map(Body::from).unwrap_or_else(Body::empty);
        let response = app
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    fn note(start: &str, end: &str, title: &str) -> String {
        json!({
            "period_start": start,
            "period_end": end,
            "title": title,
            "messages": [{"beginRendering": {"surfaceId": "main"}}],
            "data_model": {"deploys": 3},
        })
        .to_string()
    }

    async fn put_note(app: &Router, body: String) -> (StatusCode, Value) {
        send(app, Method::PUT, "/release-notes", Some(body)).await
    }

    async fn listed_titles(app: &Router) -> Vec<String> {
        let (status, body) = send(app, Method::GET, "/release-notes", None).await;
        assert_eq!(status, StatusCode::OK);
        let notes = body["notes"].as_array().unwrap();
        notes
            .iter()
            .map(|n| n["title"].as_str().unwrap().to_owned())
            .collect()
    }

    #[tokio::test]
    async fn canonical_pg_pool_routes_share_one_guard() {
        let app = app(None);
        let expected = json!({
            "error": "canonical PostgreSQL pool unavailable",
            "code": "database",
            "context": {},
        });
        for path in ["/campaigns", "/release-notes"] {
            let (status, body) = send(&app, Method::GET, path, None).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
            assert_eq!(body, expected, "{path}");
        }
    }

    #[tokio::test]
    async fn release_notes_put_replace_list_get_and_retention_pg() {
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let app = app(Some(pool.clone()));
        let today: NaiveDate = sqlx::query_scalar("SELECT CURRENT_DATE")
            .fetch_one(&pool)
            .await
            .unwrap();
        let date = |days_ago| (today - Days::new(days_ago)).to_string();
        let (start, end) = (date(7), date(6));

        // Upload, then the same period again: the second PUT replaces the first.
        let (status, first) = put_note(&app, note(&start, &end, "first")).await;
        assert_eq!(status, StatusCode::OK, "{first}");
        assert_eq!(first["replaced"], json!(false));
        let second = json!({"period_start": start, "period_end": end,
            "title": "second", "messages": [{"surfaceUpdate": {"surfaceId": "main"}}],
            "data_model": {"deploys": 5}});
        let (status, replaced) = put_note(&app, second.to_string()).await;
        assert_eq!(status, StatusCode::OK, "{replaced}");
        assert_eq!(replaced["replaced"], json!(true));
        assert_eq!(replaced["id"], first["id"]);
        assert!(replaced.get("messages").is_none(), "PUT answers a summary");

        // The list is ordered by period_end, newest first.
        put_note(&app, note(&date(2), &date(1), "newest")).await;
        assert_eq!(listed_titles(&app).await, ["newest", "second"]);

        // One issue in full; unknown ids are 404.
        let path = format!("/release-notes/{}", first["id"]);
        let (status, full) = send(&app, Method::GET, &path, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(full["title"], json!("second"));
        assert_eq!(full["period_start"], json!(start));
        assert_eq!(full["messages"], second["messages"]);
        assert_eq!(full["data_model"], json!({"deploys": 5}));
        for missing in ["/release-notes/999999", "/release-notes/not-a-number"] {
            assert_eq!(
                send(&app, Method::GET, missing, None).await.0,
                StatusCode::NOT_FOUND
            );
        }

        let (status, old) = put_note(&app, note(&date(31), &date(30), "month-old")).await;
        assert_eq!(status, StatusCode::OK, "{old}");
        let today = date(0);
        let (status, body) = put_note(&app, note(&today, &today, "today")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["expired_deleted"], json!(0));
        let old_path = format!("/release-notes/{}", old["id"]);
        let (status, full) = send(&app, Method::GET, &old_path, None).await;
        assert_eq!(status, StatusCode::OK, "{full}");
        assert_eq!(full["title"], json!("month-old"));
        let all = ["today", "newest", "second", "month-old"];
        assert_eq!(listed_titles(&app).await, all);

        put_note(&app, note(&date(32), &date(30), "same-end")).await;
        let mut pages = Vec::new();
        let mut path = "/release-notes?limit=2".to_owned();
        loop {
            let (status, page) = send(&app, Method::GET, &path, None).await;
            assert_eq!(status, StatusCode::OK, "{page}");
            let notes = page["notes"].as_array().unwrap();
            pages.push(notes.iter().map(|n| n["title"].clone()).collect::<Vec<_>>());
            let Some(cursor) = page["next_cursor"].as_str() else {
                assert_eq!(page.get("next_cursor"), Some(&Value::Null));
                break;
            };
            path = format!("/release-notes?limit=2&cursor={cursor}");
        }
        let expected = [
            vec!["today", "newest"],
            vec!["second", "month-old"],
            vec!["same-end"],
        ];
        assert_eq!(json!(pages), json!(expected));
        let (status, body) = send(&app, Method::GET, "/release-notes?cursor=bad", None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["context"]["reason"], json!("invalid_cursor"));
        drop(pool);
        fixture.drop().await;
    }

    async fn asset(
        app: &Router,
        name: &str,
        upload: Option<(&str, &[u8])>,
    ) -> axum::response::Response {
        let request = Request::builder()
            .uri(format!("/release-notes/assets/{name}"))
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
        let request = match upload {
            Some((mime, bytes)) => request
                .method(Method::PUT)
                .header(header::CONTENT_TYPE, mime)
                .body(Body::from(bytes.to_vec())),
            None => request.method(Method::GET).body(Body::empty()),
        };
        app.clone().oneshot(request.unwrap()).await.unwrap()
    }

    #[tokio::test]
    async fn release_note_assets_put_get_replace_and_reject_invalid_uploads() {
        use base64::{Engine as _, engine::general_purpose::STANDARD};

        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let app = app(Some(pool.clone()));
        let today: NaiveDate = sqlx::query_scalar("SELECT CURRENT_DATE")
            .fetch_one(&pool)
            .await
            .unwrap();
        let png = STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABAQAAAAA3bvkkAAAACklEQVQI12NoAAAAggCB3UNq9AAAAABJRU5ErkJggg==").unwrap();
        let black = STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABAQAAAAA3bvkkAAAACklEQVQI12NgAAAAAgAB4iG8MwAAAABJRU5ErkJggg==").unwrap();
        let jpeg = STANDARD.decode("/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAMCAgICAgMCAgIDAwMDBAYEBAQEBAgGBgUGCQgKCgkICQkKDA8MCgsOCwkJDRENDg8QEBEQCgwSExIQEw8QEBD/wAALCAABAAEBAREA/8QAFAABAAAAAAAAAAAAAAAAAAAACf/EABQQAQAAAAAAAAAAAAAAAAAAAAD/2gAIAQEAAD8AVN//2Q==").unwrap();
        let webp = STANDARD
            .decode("UklGRiQAAABXRUJQVlA4IBgAAAAwAQCdASoBAAEAAgA0JaQAA3AA/vuUAAA=")
            .unwrap();
        let name = format!("{today}-8679-%ED%99%94%EB%A9%B4%201.png");
        let limit = 2 * 1024 * 1024;
        let upload = async |file: &str, mime: &str, data: &[u8], expected: StatusCode| {
            let response = asset(&app, file, Some((mime, data))).await;
            assert_eq!(response.status(), expected, "{file} {mime}");
        };
        let verify = async |file: &str, mime: &str, data: &[u8]| {
            let get = asset(&app, file, None).await;
            assert_eq!(get.status(), StatusCode::OK);
            assert_eq!(get.headers()[header::CONTENT_TYPE], mime);
            assert_eq!(get.headers()[header::CACHE_CONTROL], "no-store");
            assert_eq!(get.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
            let body = to_bytes(get.into_body(), limit).await.unwrap();
            assert_eq!(body.as_ref(), data);
        };
        let jpeg_name = format!("{today}-8679-desktop.JPEG");
        let webp_name = format!("{}-8679-mobile.webp", today - Days::new(7));
        for (file, mime, bytes) in [
            (&name, "image/png", &png),
            (&jpeg_name, "image/jpeg", &jpeg),
            (&webp_name, "image/webp", &webp),
            (&name, "image/png", &black),
        ] {
            upload(file, mime, bytes, StatusCode::NO_CONTENT).await;
            verify(file, mime, bytes).await;
        }
        for method in [Method::PUT, Method::GET] {
            let request = Request::builder()
                .method(method)
                .uri(format!("/release-notes/assets/{name}"))
                .body(Body::empty())
                .unwrap();
            let denied = app.clone().oneshot(request).await.unwrap();
            assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
        }
        let wrong_type = StatusCode::UNSUPPORTED_MEDIA_TYPE;
        upload(&name, "image/jpeg", &jpeg, wrong_type).await;
        upload(&name, "image/png", &jpeg, wrong_type).await;
        upload(&name, "image/jpeg", &png, wrong_type).await;
        let gif = format!("{today}-8679-animated.gif");
        upload(&gif, "image/gif", b"GIF89a", wrong_type).await;
        for invalid in [
            "2026-02-30-8679-example.png",
            "2026-12-03-0-example.png",
            "2026-12-03-8679-.png",
            "2026-12-03-8679-example%2F..%2Fother.png",
            "2026-12-03-8679-example%5Cother.png",
        ] {
            upload(invalid, "image/png", &png, StatusCode::BAD_REQUEST).await;
        }
        let mut big = png.clone();
        big.resize(limit, 0);
        let other = format!("{today}-8679-large.png");
        let missing = asset(&app, &other, None).await;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        upload(&other, "image/png", &big, StatusCode::NO_CONTENT).await;
        big.push(0);
        upload(&name, "image/png", &big, StatusCode::PAYLOAD_TOO_LARGE).await;

        let old = format!("{}-8679-old.png", today - Days::new(30));
        upload(&old, "image/png", &png, StatusCode::NO_CONTENT).await;
        let date = today.to_string();
        let (status, body) = put_note(&app, note(&date, &date, "published")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["expired_deleted"], 0);
        verify(&old, "image/png", &png).await;
        verify(&name, "image/png", &black).await;
        drop(app);
        drop(pool);
        fixture.drop().await;
    }

    #[tokio::test]
    async fn release_note_assets_video_put_get_replace_seek_and_reject_invalid_uploads() {
        use base64::{Engine as _, engine::general_purpose::STANDARD};

        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let app = app(Some(pool.clone()));
        let mp4 = STANDARD.decode(concat!(
            "AAAAIGZ0eXBpc29tAAACAGlzb21pc28yYXZjMW1wNDEAAAMobW9vdgAAAGxtdmhkAAAAAAAAAAAAAAAAAABAAAAA",
            "gAAAAQAAAQAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAA",
            "AAAAAAAAAAAAAAAAAAAAAgAAAlN0cmFrAAAAXHRraGQAAAADAAAAAAAAAAAAAAABAAAAAAAAgAAAAAAAAAAAAAAA",
            "AAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAABAAAAAABAAAAAQAAAAAAAkZWR0cwAAABxlbHN0",
            "AAAAAAAAAAEAAIAAAAAAAAABAAAAAAHLbWRpYQAAACBtZGhkAAAAAAAAAAAAAAAAAABAAAAAgABVxAAAAAAALWhk",
            "bHIAAAAAAAAAAHZpZGUAAAAAAAAAAAAAAABWaWRlb0hhbmRsZXIAAAABdm1pbmYAAAAUdm1oZAAAAAEAAAAAAAAA",
            "AAAAACRkaW5mAAAAHGRyZWYAAAAAAAAAAQAAAAx1cmwgAAAAAQAAATZzdGJsAAAAtnN0c2QAAAAAAAAAAQAAAKZh",
            "dmMxAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAAAABAAEABIAAAASAAAAAAAAAABFExhdmM2My4xLjEwMiBsaWJ4MjY0",
            "AAAAAAAAAAAAAAAAGP//AAAALGF2Y0MBQsAK/+EAFWdCwAraewEQAAADABAAAAMAIPEiagEABGjOD8gAAAAQcGFz",
            "cAAAAAEAAAABAAAAFGJ0cnQAAAAAAAAJ3AAAAIAAAAAYc3R0cwAAAAAAAAABAAAAAgAAQAAAAAAUc3RzcwAAAAAA",
            "AAABAAAAAQAAABxzdHNjAAAAAAAAAAEAAAABAAAAAgAAAAEAAAAcc3RzegAAAAAAAAAAAAAAAgAAABcAAAAJAAAA",
            "FHN0Y28AAAAAAAAAAQAAA1gAAABhdWR0YQAAAFltZXRhAAAAAAAAACFoZGxyAAAAAAAAAABtZGlyYXBwbAAAAAAA",
            "AAAAAAAAACxpbHN0AAAAJKl0b28AAAAcZGF0YQAAAAEAAAAATGF2ZjYzLjEuMTAyAAAACGZyZWUAAAAobWRhdAAA",
            "ABNliIQ6EYoAAjFxwABDyjgACAXgAAAABUGaIBSl",
        )).unwrap();
        let webm = STANDARD.decode(concat!(
            "GkXfo59ChoEBQveBAULygQRC84EIQoKEd2VibUKHgQJChYECGFOAZwEAAAAAAAI5EU2bdLpNu4tTq4QVSalmU6yB",
            "oU27i1OrhBZUrmtTrIHWTbuMU6uEElTDZ1OsggEyTbuMU6uEHFO7a1OsggIj7AEAAAAAAABZAAAAAAAAAAAAAAAA",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "AAAAAAAAAAAAAAAVSalmsCrXsYMPQkBNgIxMYXZmNjMuMS4xMDJXQYxMYXZmNjMuMS4xMDJEiYhAn0AAAAAAABZU",
            "rmvXrgEAAAAAAABO14EBc8WI6TtOzj2a3pacgQAitZyDdW5kiIEAhoVWX1ZQOIOBASPjg4Q7msoA4JCwgRC6gRCa",
            "gQJVsIRVuYEBVe6BAOwBAAAAAAAAAgAAElTDZ/pzc59jwIBnyJlFo4dFTkNPREVSRIeMTGF2ZjYzLjEuMTAyc3PV",
            "Y8CLY8WI6TtOzj2a3pZnyKBFo4dFTkNPREVSRIeTTGF2YzYzLjEuMTAyIGxpYnZweGfIoUWjiERVUkFUSU9ORIeT",
            "MDA6MDA6MDIuMDAwMDAwMDAwAB9DtnXt54EAo72BAACAsAIAnQEqEAAQAABHCIWFiJmEiAICAnWqA/gCDP37AP7/",
            "TRL//Eqn8SqfxKp/8Sqf/Rh/DD+GH94Qo6mBA+gAsQEABRCsABgAMD/0DADvAP7yZq/9cB+cB+cB/Mt4Hh+Hh+G6",
            "ABxTu2uRu4+zgQC3iveBAfGCAbHwgQM=",
        )).unwrap();
        let name = "2026-12-24-8679-demo.mp4";
        let webm_name = "2026-12-24-8679-demo.webm";
        let upload = async |file: &str, mime: &str, data: &[u8], expected: StatusCode| {
            let response = asset(&app, file, Some((mime, data))).await;
            assert_eq!(response.status(), expected, "{file} {mime}");
        };
        let limit = 16 * 1024 * 1024;
        for (file, mime, bytes) in [
            (name, "video/mp4", mp4.as_slice()),
            (webm_name, "video/webm", webm.as_slice()),
        ] {
            upload(file, mime, bytes, StatusCode::NO_CONTENT).await;
            let response = asset(&app, file, None).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CONTENT_TYPE], mime);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            assert_eq!(
                response.headers()[header::X_CONTENT_TYPE_OPTIONS],
                "nosniff"
            );
            assert_eq!(response.headers()[header::ACCEPT_RANGES], "bytes");
            assert_eq!(
                response.headers()[header::CONTENT_LENGTH].to_str().unwrap(),
                bytes.len().to_string()
            );
            assert_eq!(
                to_bytes(response.into_body(), limit)
                    .await
                    .unwrap()
                    .as_ref(),
                bytes
            );
        }

        let unsupported = StatusCode::UNSUPPORTED_MEDIA_TYPE;
        upload(name, "video/mp4", &webm, unsupported).await;
        upload(webm_name, "video/webm", &mp4, unsupported).await;
        upload(name, "video/webm", &webm, unsupported).await;
        upload(webm_name, "video/mp4", &mp4, unsupported).await;
        upload(
            name,
            "video/mp4",
            b"\0\0\0\x14ftypisom\0\0\0\0isom",
            unsupported,
        )
        .await;
        upload(
            webm_name,
            "video/webm",
            b"\x1a\x45\xdf\xa3\x80",
            unsupported,
        )
        .await;
        let wrong_name = "2026-12-24-8679-demo%2F..%2Fother.mp4";
        upload(wrong_name, "video/mp4", &mp4, StatusCode::BAD_REQUEST).await;

        for method in [Method::PUT, Method::GET] {
            let request = Request::builder()
                .method(method)
                .uri(format!("/release-notes/assets/{name}"))
                .header(header::CONTENT_TYPE, "video/mp4")
                .header(header::RANGE, "bytes=0-7")
                .body(Body::from(mp4.clone()))
                .unwrap();
            assert_eq!(
                app.clone().oneshot(request).await.unwrap().status(),
                StatusCode::UNAUTHORIZED
            );
        }
        let len = mp4.len();
        let request = Request::builder()
            .method(Method::HEAD)
            .uri(format!("/release-notes/assets/{name}"))
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
            .header(header::RANGE, "bytes=0-7")
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!response.headers().contains_key(header::CONTENT_RANGE));
        assert_eq!(
            response.headers()[header::CONTENT_LENGTH].to_str().unwrap(),
            len.to_string()
        );
        assert!(
            to_bytes(response.into_body(), limit)
                .await
                .unwrap()
                .is_empty()
        );
        for (range, start, end) in [
            ("bytes=0-7".to_owned(), 0, 7),
            ("bytes=-5".to_owned(), len - 5, len - 1),
            (format!("bytes={}-", len - 3), len - 3, len - 1),
            (format!("bytes=5-{}", len + 10), 5, len - 1),
            (format!("bytes=-{}", len + 10), 0, len - 1),
        ] {
            let request = Request::builder()
                .uri(format!("/release-notes/assets/{name}"))
                .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
                .header(header::RANGE, &range)
                .body(Body::empty())
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT, "{range}");
            assert_eq!(
                response.headers()[header::CONTENT_RANGE].to_str().unwrap(),
                format!("bytes {start}-{end}/{len}")
            );
            assert_eq!(
                response.headers()[header::CONTENT_LENGTH].to_str().unwrap(),
                (end - start + 1).to_string()
            );
            assert_eq!(response.headers()[header::CONTENT_TYPE], "video/mp4");
            assert_eq!(response.headers()[header::ACCEPT_RANGES], "bytes");
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            assert_eq!(
                response.headers()[header::X_CONTENT_TYPE_OPTIONS],
                "nosniff"
            );
            assert_eq!(
                to_bytes(response.into_body(), limit)
                    .await
                    .unwrap()
                    .as_ref(),
                &mp4[start..=end]
            );
        }
        for range in [
            format!("bytes={len}-"),
            "bytes=5-3".to_owned(),
            "bytes=-0".to_owned(),
            "bytes=bad".to_owned(),
        ] {
            let request = Request::builder()
                .uri(format!("/release-notes/assets/{name}"))
                .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
                .header(header::RANGE, &range)
                .body(Body::empty())
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(
                response.status(),
                StatusCode::RANGE_NOT_SATISFIABLE,
                "{range}"
            );
            assert_eq!(
                response.headers()[header::CONTENT_RANGE].to_str().unwrap(),
                format!("bytes */{len}")
            );
        }
        for (range, if_range) in [
            ("bytes=0-7,8-9", None),
            ("other=0-7", None),
            ("bytes=0-7", Some("\"old\"")),
        ] {
            let request = Request::builder()
                .uri(format!("/release-notes/assets/{name}"))
                .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
                .header(header::RANGE, range);
            let request = match if_range {
                Some(value) => request.header(header::IF_RANGE, value),
                None => request,
            };
            let response = app
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{range}");
            assert!(!response.headers().contains_key(header::CONTENT_RANGE));
            assert_eq!(
                to_bytes(response.into_body(), limit)
                    .await
                    .unwrap()
                    .as_ref(),
                mp4.as_slice()
            );
        }

        let mut replacement = mp4.clone();
        replacement.extend_from_slice(&((limit - len) as u32).to_be_bytes());
        replacement.extend_from_slice(b"free");
        replacement.resize(limit, 0);
        upload(name, "video/mp4", &replacement, StatusCode::NO_CONTENT).await;
        let response = asset(&app, name, None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_LENGTH].to_str().unwrap(),
            limit.to_string()
        );
        assert_eq!(
            to_bytes(response.into_body(), limit)
                .await
                .unwrap()
                .as_ref(),
            replacement.as_slice()
        );
        replacement.push(0);
        upload(
            name,
            "video/mp4",
            &replacement,
            StatusCode::PAYLOAD_TOO_LARGE,
        )
        .await;
        upload(
            webm_name,
            "video/webm",
            &replacement,
            StatusCode::PAYLOAD_TOO_LARGE,
        )
        .await;
        let response = asset(&app, name, None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            to_bytes(response.into_body(), limit)
                .await
                .unwrap()
                .as_ref(),
            &replacement[..limit]
        );
        assert_eq!(
            asset(&app, "2026-12-24-8679-missing.mp4", None)
                .await
                .status(),
            StatusCode::NOT_FOUND
        );

        let png = STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABAQAAAAA3bvkkAAAACklEQVQI12NoAAAAggCB3UNq9AAAAABJRU5ErkJggg==").unwrap();
        let mut image = png.clone();
        image.resize(2 * 1024 * 1024, 0);
        upload(
            "2026-12-24-8679-demo.png",
            "image/png",
            &image,
            StatusCode::NO_CONTENT,
        )
        .await;
        image.push(0);
        upload(
            "2026-12-24-8679-demo.png",
            "image/png",
            &image,
            StatusCode::PAYLOAD_TOO_LARGE,
        )
        .await;
        drop(app);
        drop(pool);
        fixture.drop().await;
    }

    #[tokio::test]
    async fn release_notes_put_rejects_bad_bodies_before_storage() {
        let app = app(None);
        let filler = "x".repeat(BODY_LIMIT_BYTES);
        let oversized = note("2026-12-01", "2026-12-02", &filler);
        let (status, body) = put_note(&app, oversized).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
        assert_eq!(body["context"]["limit_bytes"], json!(BODY_LIMIT_BYTES));

        let body = |messages: Value, data_model: Value| {
            json!({"period_start": "2026-12-01", "period_end": "2026-12-02",
                "title": "t", "messages": messages, "data_model": data_model})
            .to_string()
        };
        // Ten bytes but not YYYY-MM-DD: chrono alone accepts a short field and a leading space.
        for bad in [
            note("2026-12-1", "2026-12-02", "t"),
            note("2026-1- 02", "2026-01-03", "t"),
            note("+10000-01-02", "+10000-01-03", "t"),
            note("2026-01-02", "2026- 1-03", "t"),
            note("2026-12-03", "2026-12-02", "t"),
            body(json!({}), json!({})),
            body(json!([]), json!([])),
        ] {
            assert_eq!(
                put_note(&app, bad.clone()).await.0,
                StatusCode::BAD_REQUEST,
                "{bad}"
            );
        }
    }
}
