//! Release notes: the generator PUTs one issue per period into PG `release_notes`; the dashboard
//! lists and reads them. PUT purges rows with a period end more than 7 days ago, and reads hide them.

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

pub(super) mod assets;

/// The whole PUT body, A2UI messages included, must fit in this many bytes.
pub const BODY_LIMIT_BYTES: usize = 1024 * 1024;

/// Retention is measured in calendar days from `period_end`.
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

fn database(error: sqlx::Error) -> AppError {
    tracing::error!(%error, "release notes database operation failed");
    AppError::internal("release notes database operation failed").with_code(ErrorCode::Database)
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
    let mut tx = state.require_pg_pool()?.begin().await.map_err(database)?;
    sqlx::query("DELETE FROM release_note_assets WHERE period_end < CURRENT_DATE - $1::int")
        .bind(RETENTION_DAYS)
        .execute(&mut *tx)
        .await
        .map_err(database)?;
    let expired =
        sqlx::query("DELETE FROM release_notes WHERE period_end < CURRENT_DATE - $1::int")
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
         FROM release_notes WHERE period_end >= CURRENT_DATE - $1::int
         ORDER BY period_end DESC, period_start DESC, id DESC",
    )
    .bind(RETENTION_DAYS)
    .fetch_all(state.require_pg_pool()?)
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
             WHERE id = $1 AND period_end >= CURRENT_DATE - $2::int",
    )
    .bind(id)
    .bind(RETENTION_DAYS)
    .fetch_optional(state.require_pg_pool()?)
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
        let engine = crate::ke_engine_test_host::policy_engine(&config).expect("test engine");
        let broadcast_tx = crate::eventbus::new_broadcast();
        let state = AppState {
            pg_pool: pool,
            engine,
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
        for path in ["/campaigns", "/server-campaigns", "/release-notes"] {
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
        crate::server::dashboard_contract_tests::check(
            "release_note_detail",
            Some(status.as_u16()),
            &full,
        );
        let (status, list) = send(&app, Method::GET, "/release-notes", None).await;
        crate::server::dashboard_contract_tests::check(
            "release_note_list",
            Some(status.as_u16()),
            &list,
        );
        assert_eq!(full["data_model"], json!({"deploys": 5}));
        for missing in ["/release-notes/999999", "/release-notes/not-a-number"] {
            assert_eq!(
                send(&app, Method::GET, missing, None).await.0,
                StatusCode::NOT_FOUND
            );
        }

        // A fresh upload can already be expired if its period ended eight days ago.
        let (status, expired) = put_note(&app, note(&date(9), &date(8), "expired")).await;
        assert_eq!(status, StatusCode::OK, "{expired}");
        assert_eq!(listed_titles(&app).await, ["newest", "second"]);
        let expired_path = format!("/release-notes/{}", expired["id"]);
        assert_eq!(
            send(&app, Method::GET, &expired_path, None).await.0,
            StatusCode::NOT_FOUND
        );

        let today = date(0);
        let (status, body) = put_note(&app, note(&today, &today, "today")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["expired_deleted"], json!(1));
        let (left,): (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM release_notes WHERE title = 'expired'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(left, 0);
        assert_eq!(listed_titles(&app).await, ["today", "newest", "second"]);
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

        let expired = format!("{}-8679-old.png", today - Days::new(8));
        upload(&expired, "image/png", &png, StatusCode::NO_CONTENT).await;
        let hidden = asset(&app, &expired, None).await;
        assert_eq!(hidden.status(), StatusCode::NOT_FOUND);
        assert_eq!(hidden.headers()[header::CACHE_CONTROL], "no-store");
        let expired_exists = async || {
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM release_note_assets WHERE name = $1)",
            )
            .bind(&expired)
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        assert!(expired_exists().await);
        let date = today.to_string();
        let (status, body) = put_note(&app, note(&date, &date, "published")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["expired_deleted"], 0);
        assert!(!expired_exists().await);
        verify(&name, "image/png", &black).await;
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
