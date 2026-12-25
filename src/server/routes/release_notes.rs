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
             data_model = EXCLUDED.data_model,
             updated_at = CASE WHEN (release_notes.title,release_notes.messages,release_notes.data_model)
                IS DISTINCT FROM (EXCLUDED.title,EXCLUDED.messages,EXCLUDED.data_model)
                THEN NOW() ELSE release_notes.updated_at END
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

    use crate::test_support::wait::{WAIT_CAP, await_within};

    const TOKEN: &str = "release-notes-test-token";

    fn app(pool: Option<sqlx::PgPool>) -> Router {
        let mut config = crate::config::Config::default();
        config.server.auth_token = Some(TOKEN.into());
        personal_app(pool, config)
    }

    fn personal_app(pool: Option<sqlx::PgPool>, config: crate::config::Config) -> Router {
        let broadcast_tx = crate::eventbus::new_broadcast();
        let state = AppState {
            pg_pool: pool,
            config: Arc::new(config),
            batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
            broadcast_tx,
            health_registry: None,
            cluster_instance_id: None,
        };
        super::super::domains::admin::router(state.clone())
            .merge(super::super::domains::runtime::personal(state.clone()))
            .layer(axum::Extension(
                super::super::request_actor::OriginRule::new(|headers| {
                    (headers.get("origin")?.to_str().ok()? == "https://dashboard.test")
                        .then(|| "https://dashboard.test".to_string())
                }),
            ))
            .with_state(state)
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
        let url = format!(
            "/calendar/entries?from={}&to={}&source=release_note",
            date(30),
            date(29)
        );
        let (status, calendar) = send(&app, Method::GET, &url, None).await;
        assert_eq!(status, StatusCode::OK, "{calendar}");
        let entries = calendar["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["id"], format!("release_note:{}", old["id"]));
        assert_eq!(entries[0]["start_date"], date(30));
        assert_eq!(entries[0]["end_date"], date(29));
        assert_eq!(entries[0]["all_day"], true);
        assert_eq!(entries[0]["title"], "month-old");
        assert_eq!(entries[0]["url"], format!("/api{old_path}"));
        assert!(entries[0].get("messages").is_none() && entries[0].get("data_model").is_none());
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

    async fn personal_request(
        app: &Router,
        method: Method,
        path: &str,
        session: Option<&str>,
        tag: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, axum::http::HeaderMap, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
            .header(header::ORIGIN, "https://dashboard.test");
        if let Some(session) = session {
            request = request.header(header::COOKIE, format!("adk_user_session={session}"));
        }
        if let Some(tag) = tag {
            request = request.header(header::IF_NONE_MATCH, tag);
        }
        let body = match body {
            Some(value) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(value.to_string())
            }
            None => Body::empty(),
        };
        let response = app
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, headers, value)
    }

    #[tokio::test]
    async fn calendar_and_my_tasks_enforce_device_sessions_and_revisions_pg() {
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let owner = crate::db::user_sessions::Secret::generate();
        let mut config = crate::config::Config::default();
        config.server.auth_token = Some(TOKEN.into());
        config.discord.owner_id = Some(42);
        config.integrations.reminders = Some(crate::config::RemindersConfig {
            owner_id: "42".to_owned(),
            worker_instance_id: "fixture-mac".to_owned(),
            bridge_path: "/nothing-running/reminders".into(),
            command_marker_verified: false,
        });
        sqlx::query(
            "INSERT INTO user_sessions(token_hash,user_id,discord_user_id,secure,expires_at)
                     VALUES ($1,'u_owner','42',true,now()+interval '30 days')",
        )
        .bind(&owner.hash)
        .execute(&pool)
        .await
        .unwrap();
        let app = personal_app(Some(pool.clone()), config);
        let cookie = Some(owner.token.as_str());
        let range = "/calendar/entries?from=2026-12-24&to=2026-12-25";
        let (status, _, restricted) =
            personal_request(&app, Method::GET, range, None, None, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(restricted["sources"]["google"]["status"], "restricted");
        for path in ["/my-tasks", "/my-tasks?completed=true"] {
            let (status, _, denial) =
                personal_request(&app, Method::GET, path, None, None, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            assert_eq!(denial["context"]["reason"], "owner_required");
        }

        let payload = json!({"title":"manual fixture","start_date":"2026-12-24","end_date":"2026-12-25","all_day":true,"idempotency_key":"calendar-create"});
        let (status, _, saved) = personal_request(
            &app,
            Method::POST,
            "/calendar/entries",
            cookie,
            None,
            Some(payload.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{saved}");
        let (_, _, replayed) = personal_request(
            &app,
            Method::POST,
            "/calendar/entries",
            cookie,
            None,
            Some(payload.clone()),
        )
        .await;
        assert_eq!(replayed["entry"]["id"], saved["entry"]["id"]);
        let mut collision = payload;
        collision["title"] = json!("not the same");
        let (status, _, wrong_key) = personal_request(
            &app,
            Method::POST,
            "/calendar/entries",
            cookie,
            None,
            Some(collision),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(wrong_key["context"]["reason"], "idempotency_conflict");
        let entry = &saved["entry"];
        let path = format!("/calendar/entries/{}", entry["id"].as_str().unwrap());
        let (status, _, changed) = personal_request(
            &app,
            Method::PATCH,
            &path,
            cookie,
            None,
            Some(json!({"title":"new fixture title","expected_revision":entry["revision"]})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{changed}");
        let (status, _, rejected) = personal_request(
            &app,
            Method::PATCH,
            &path,
            cookie,
            None,
            Some(json!({"title":"out of date","expected_revision":entry["revision"]})),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(rejected["context"]["reason"], "entry_revision_conflict");
        let (status, headers, listed) =
            personal_request(&app, Method::GET, range, None, None, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(listed["entries"][0]["title"], "new fixture title");
        let tag = headers[header::ETAG].to_str().unwrap();
        let (status, headers, empty) =
            personal_request(&app, Method::GET, range, None, Some(tag), None).await;
        assert_eq!((status, empty), (StatusCode::NOT_MODIFIED, Value::Null));
        assert!(
            headers[header::CACHE_CONTROL]
                .to_str()
                .unwrap()
                .contains("private")
        );
        let path = format!("{path}?expected_revision={}", changed["entry"]["revision"]);
        assert_eq!(
            personal_request(&app, Method::DELETE, &path, cookie, None, None)
                .await
                .0,
            StatusCode::OK
        );
        assert!(
            personal_request(&app, Method::GET, range, None, None, None)
                .await
                .2["entries"]
                .as_array()
                .unwrap()
                .is_empty()
        );

        use crate::db::my_tasks::{self, DeviceList, DeviceSnapshot};
        my_tasks::ingest_snapshot(
            &pool,
            "42",
            DeviceSnapshot {
                lists: vec![DeviceList {
                    id: "list-fixture".into(),
                    name: "fixture".into(),
                }],
                tasks: vec![],
            },
        )
        .await
        .unwrap();
        let task = json!({"list_id":"list-fixture","title":"private fixture","due_at":"2026-12-24T02:03:04.125Z","idempotency_key":"task-create"});
        let (status, _, created) = personal_request(
            &app,
            Method::POST,
            "/my-tasks",
            cookie,
            None,
            Some(task.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{created}");
        assert_eq!(created["task"]["sync_state"], "pending");
        assert_eq!(created["task"]["due_at"], "2026-12-24T02:03:04.125Z");
        let (status, _, replayed) =
            personal_request(&app, Method::POST, "/my-tasks", cookie, None, Some(task)).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(replayed["task"]["id"], created["task"]["id"]);
        let (status, headers, result) =
            personal_request(&app, Method::GET, "/my-tasks", cookie, None, None).await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(result["sources"]["reminders"]["status"], "stale");
        let (status, _, deny) = personal_request(
            &app,
            Method::GET,
            "/my-tasks",
            None,
            Some(headers[header::ETAG].to_str().unwrap()),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(!deny.to_string().contains("private fixture"));
        drop(app);
        pool.close().await;
        fixture.drop().await;
    }

    #[tokio::test]
    async fn only_returning_owner_calendar_views_can_request_one_refresh_pg() {
        use crate::config::GoogleCalendarConfig;
        use crate::db::user_sessions::Secret;
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let owner = Secret::generate();
        let member = Secret::generate();
        let credentials = tempfile::NamedTempFile::new().unwrap();
        let credential = Secret::generate().token;
        std::fs::write(credentials.path(), json!(credential).to_string()).unwrap();
        let logs = tempfile::NamedTempFile::new().unwrap();
        crate::logging::test_capture::pin_callsite_interest();
        let _logging = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::DEBUG)
                .with_writer(Arc::new(logs.reopen().unwrap()))
                .finish(),
        );
        let mut config = crate::config::Config::default();
        config.server.auth_token = Some(TOKEN.into());
        config.discord.owner_id = Some(42);
        config.integrations.google_calendar = Some(GoogleCalendarConfig {
            owner_id: "42".into(),
            calendar_id: "primary".into(),
            credentials_file: credentials.path().to_owned(),
        });
        config.integrations.reminders = Some(crate::config::RemindersConfig {
            owner_id: "42".into(),
            worker_instance_id: "fixture-mac".into(),
            bridge_path: "/nothing-running/reminders".into(),
            command_marker_verified: false,
        });
        sqlx::query("INSERT INTO dashboard_users(id,name,color,role,discord_user_id) VALUES('u_member','fixture','#404040','member','43')")
            .execute(&pool).await.unwrap();
        for (user, discord, hash) in [
            ("u_member", "43", &member.hash),
            ("u_owner", "42", &owner.hash),
        ] {
            sqlx::query(
                "INSERT INTO user_sessions(token_hash,user_id,discord_user_id,secure,expires_at)
                VALUES ($1,$2,$3,true,now()+interval '30 days')",
            )
            .bind(hash)
            .bind(user)
            .bind(discord)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query("INSERT INTO google_calendar_sync(owner_id,calendar_id,sync_token,checked_at,synced_at)
                     VALUES ('42','primary','sync-fixture',now()-interval '2 minutes',now()-interval '2 minutes')")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO google_calendar_events(owner_id,calendar_id,event_id,title,description,start_date,end_date,updated_at)
                     VALUES ('42','primary','device-meeting','owner-only fixture','private details','2026-12-24','2026-12-25',now())")
            .execute(&pool).await.unwrap();
        sqlx::raw_sql("CREATE TABLE fixture_calendar_claims(n int);
             CREATE FUNCTION fixture_calendar_claim() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN INSERT INTO fixture_calendar_claims VALUES(1); RETURN NULL; END; $$;
             CREATE TRIGGER fixture_calendar_claim AFTER UPDATE OF lease_id ON google_calendar_sync
             FOR EACH ROW WHEN (NEW.lease_id IS NOT NULL) EXECUTE FUNCTION fixture_calendar_claim();")
            .execute(&pool).await.unwrap();
        let app = personal_app(Some(pool.clone()), config);
        let range = "/calendar/entries?from=2026-12-24&to=2026-12-25";
        let count = || async {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM fixture_calendar_claims")
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        let (status, _, saved) = personal_request(
            &app,
            Method::POST,
            "/calendar/entries",
            Some(&owner.token),
            None,
            Some(json!({"title":"manual fixture","start_date":"2026-12-24","end_date":"2026-12-25","idempotency_key":"manual"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{saved}");
        let (status, saved) =
            put_note(&app, note("2026-12-24", "2026-12-24", "note fixture")).await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        let titles = |view: &Value| -> Vec<String> {
            let entries = view["entries"].as_array().unwrap();
            entries
                .iter()
                .map(|entry| entry["title"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(count().await, 0);
        for cookie in [None, Some(member.token.as_str())] {
            let (status, _, result) =
                personal_request(&app, Method::GET, range, cookie, None, None).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(result["sources"]["google"]["status"], "restricted");
            assert_eq!(titles(&result), ["manual fixture", "note fixture"]);
            assert!(!result.to_string().contains("device-meeting"));
            assert_eq!(
                personal_request(&app, Method::GET, "/my-tasks", cookie, None, None)
                    .await
                    .0,
                StatusCode::FORBIDDEN
            );
        }
        let manual_range = format!("{range}&source=manual");
        assert_eq!(
            personal_request(
                &app,
                Method::GET,
                &manual_range,
                Some(&owner.token),
                None,
                None
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(count().await, 0);
        let mut listener = sqlx::postgres::PgListener::connect_with(&pool)
            .await
            .unwrap();
        listener.listen("fixture_google_failed").await.unwrap();
        sqlx::raw_sql("CREATE FUNCTION fixture_calendar_finish() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN PERFORM pg_notify('fixture_google_failed','done'); RETURN NULL; END; $$;
             CREATE TRIGGER fixture_calendar_finish AFTER UPDATE OF error_reason ON google_calendar_sync
             FOR EACH ROW WHEN (NEW.error_reason IS NOT NULL) EXECUTE FUNCTION fixture_calendar_finish();")
             .execute(&pool).await.unwrap();
        let results = futures::future::join_all((0..100).map(|_| {
            personal_request(
                &app,
                Method::GET,
                range,
                Some(owner.token.as_str()),
                None,
                None,
            )
        }))
        .await;
        for (status, _, result) in &results {
            assert_eq!(*status, StatusCode::OK);
            assert_eq!(result["entries"][0]["title"], "owner-only fixture");
            assert!(!result.to_string().contains("sync-fixture"));
        }
        tokio::time::timeout(std::time::Duration::from_secs(15), listener.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(count().await, 1);
        let (_, headers, stale) =
            personal_request(&app, Method::GET, range, Some(&owner.token), None, None).await;
        assert_eq!(stale["sources"]["google"]["status"], "stale");
        let expected = ["owner-only fixture", "manual fixture", "note fixture"];
        assert_eq!(titles(&stale), expected);
        assert_eq!(
            stale["sources"]["google"]["error"]["reason"],
            "google_auth_unavailable"
        );
        let (status, _, tasks) = personal_request(
            &app,
            Method::GET,
            "/my-tasks",
            Some(&owner.token),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{tasks}");
        assert_eq!(tasks["sources"]["reminders"]["status"], "unavailable");
        let stored: String = sqlx::query_scalar(
            "SELECT string_agg(to_jsonb(s)::text,'') FROM google_calendar_sync s",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        tracing::warn!("credential log probe");
        let logged = std::fs::read_to_string(logs.path()).unwrap();
        assert!(logged.contains("credential log probe"));
        for output in [stale.to_string(), stored, logged] {
            assert!(!output.contains(&credential));
        }
        let (status, _, foreign) = personal_request(
            &app,
            Method::GET,
            range,
            None,
            Some(headers[header::ETAG].to_str().unwrap()),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(foreign["sources"]["google"]["status"], "restricted");
        assert!(!foreign.to_string().contains("owner-only fixture"));
        sqlx::query("UPDATE user_sessions SET revoked_at=now() WHERE token_hash=$1")
            .bind(&owner.hash)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            personal_request(&app, Method::GET, range, Some(&owner.token), None, None)
                .await
                .2["sources"]["google"]["status"],
            "restricted"
        );
        drop(listener);
        drop(app);
        pool.close().await;
        fixture.drop().await;
    }

    #[tokio::test]
    async fn google_calendar_incremental_and_fenced_sync_pg() {
        use crate::db::integration_sync::{self as store, GoogleEvent};
        use crate::services::google_calendar::{
            list_parameters,
            sync::{CalendarSource, Change, Page, SyncError, run_claimed},
        };
        use chrono::{DateTime, NaiveDate, Utc};
        use std::collections::VecDeque;
        use std::sync::Mutex;

        type Step = (
            Option<&'static str>,
            Option<&'static str>,
            Result<Page, SyncError>,
            bool,
        );
        struct Script {
            steps: Mutex<VecDeque<Step>>,
            pool: sqlx::PgPool,
        }
        #[async_trait::async_trait]
        impl CalendarSource for Script {
            async fn page(
                &self,
                token: Option<&str>,
                page_token: Option<&str>,
            ) -> Result<Page, SyncError> {
                let (expected, expected_page, result, stale) = self
                    .steps
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("unexpected Google read");
                assert_eq!(token, expected);
                assert_eq!(page_token, expected_page);
                if stale {
                    let status = store::inspect_source(&self.pool, "owner", "calendar")
                        .await
                        .unwrap()
                        .0;
                    assert_eq!(status.status, store::SourceStatus::Stale);
                    let held: Vec<String> = sqlx::query_scalar(
                        "SELECT event_id FROM google_calendar_events WHERE owner_id='owner' AND calendar_id='calendar' ORDER BY event_id",
                    ).fetch_all(&self.pool).await.unwrap();
                    assert_eq!(held, ["a", "b"]);
                    let token: Option<String> = sqlx::query_scalar(
                        "SELECT sync_token FROM google_calendar_sync WHERE owner_id='owner' AND calendar_id='calendar'",
                    ).fetch_one(&self.pool).await.unwrap();
                    assert!(token.is_none());
                }
                result
            }
        }
        let event = |id: &str, title: &str| {
            Change::Event(GoogleEvent {
                event_id: id.into(),
                title: title.into(),
                description: String::new(),
                starts_at: None,
                ends_at: None,
                start_date: NaiveDate::from_ymd_opt(2026, 12, 24),
                end_date: NaiveDate::from_ymd_opt(2026, 12, 25),
                time_zone: Some("Asia/Seoul".into()),
                url: None,
                updated_at: "2026-12-24T01:02:03Z".parse::<DateTime<Utc>>().unwrap(),
            })
        };
        let page = |changes: Vec<Change>, next: Option<&str>, token: Option<&str>| Page {
            changes,
            next_page_token: next.map(str::to_owned),
            next_sync_token: token.map(str::to_owned),
        };
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let session = crate::db::user_sessions::Secret::generate();
        sqlx::query("INSERT INTO user_sessions(token_hash,user_id,discord_user_id,secure,expires_at) VALUES ($1,'u_owner','owner',true,now()+interval '30 days')")
            .bind(&session.hash).execute(&pool).await.unwrap();
        assert!(
            store::claim(&pool, "owner", "calendar", "no-device-fixture")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store::claim(&pool, "different-owner", "calendar", &session.hash)
                .await
                .unwrap()
                .is_none()
        );
        let script = Script {
            steps: Mutex::new(VecDeque::new()),
            pool: pool.clone(),
        };
        let query = list_parameters(None, None);
        assert!(query.contains(&("singleEvents", "true")));
        assert!(query.contains(&("showDeleted", "true")));
        assert!(!query.iter().any(|(k, _)| *k == "syncToken"));
        let mut expected_query = query;
        expected_query.push(("syncToken", "next-one"));
        assert_eq!(list_parameters(Some("next-one"), None), expected_query);

        let (initial_status, ready) = store::inspect_source(&pool, "owner", "calendar")
            .await
            .unwrap();
        assert!(ready);
        assert_eq!(initial_status.status, store::SourceStatus::Unavailable);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM google_calendar_sync")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
        let claims = futures::future::join_all(
            (0..100).map(|_| store::claim(&pool, "owner", "calendar", &session.hash)),
        )
        .await;
        let mut held = claims
            .into_iter()
            .filter_map(|r| r.unwrap())
            .collect::<Vec<_>>();
        assert_eq!(held.len(), 1);
        let lease = held.pop().unwrap();
        assert!(lease.sync_token.is_none());
        assert!(
            !store::inspect_source(&pool, "owner", "calendar")
                .await
                .unwrap()
                .1
        );
        let mut listener = sqlx::postgres::PgListener::connect_with(&pool)
            .await
            .unwrap();
        listener.listen("adk_dashboard").await.unwrap();

        script.steps.lock().unwrap().extend([
            (
                None,
                None,
                Ok(page(vec![event("a", "old a")], Some("p2"), None)),
                false,
            ),
            (
                None,
                Some("p2"),
                Ok(page(vec![event("b", "old b")], None, Some("next-one"))),
                false,
            ),
        ]);
        run_claimed(&pool, "owner", "calendar", &lease, &script)
            .await
            .unwrap();
        let changed: Value = serde_json::from_str(
            await_within(listener.recv(), WAIT_CAP)
                .await
                .unwrap()
                .payload(),
        )
        .unwrap();
        assert_eq!(changed["topic"], "calendar");
        assert!(changed.get("title").is_none() && changed.get("description").is_none());
        assert!(script.steps.lock().unwrap().is_empty());

        let token = || async {
            sqlx::query_scalar::<_,Option<String>>(
            "SELECT sync_token FROM google_calendar_sync WHERE owner_id='owner' AND calendar_id='calendar'")
            .fetch_one(&pool).await.unwrap()
        };
        let entries = || async {
            sqlx::query_as::<_,(String,String)>(
            "SELECT event_id,title FROM google_calendar_events WHERE owner_id='owner' AND calendar_id='calendar' ORDER BY event_id")
            .fetch_all(&pool).await.unwrap()
        };
        let due = || async {
            sqlx::query("UPDATE google_calendar_sync SET checked_at=NOW()-INTERVAL '61 seconds' WHERE owner_id='owner' AND calendar_id='calendar'")
                .execute(&pool).await.unwrap();
            assert!(
                store::inspect_source(&pool, "owner", "calendar")
                    .await
                    .unwrap()
                    .1
            );
            store::claim(&pool, "owner", "calendar", &session.hash)
                .await
                .unwrap()
                .unwrap()
        };
        assert_eq!(token().await.as_deref(), Some("next-one"));
        assert_eq!(
            entries().await,
            [
                ("a".to_owned(), "old a".to_owned()),
                ("b".to_owned(), "old b".to_owned())
            ]
        );
        assert!(
            !store::inspect_source(&pool, "owner", "calendar")
                .await
                .unwrap()
                .1
        );
        assert!(
            store::claim(&pool, "owner", "calendar", &session.hash)
                .await
                .unwrap()
                .is_none()
        );

        let lease = due().await;
        script.steps.lock().unwrap().extend([
            (
                Some("next-one"),
                None,
                Ok(page(vec![event("a", "discard")], Some("p2"), None)),
                false,
            ),
            (
                Some("next-one"),
                Some("p2"),
                Err(SyncError::Unreachable),
                false,
            ),
        ]);
        run_claimed(&pool, "owner", "calendar", &lease, &script)
            .await
            .unwrap();
        assert_eq!(token().await.as_deref(), Some("next-one"));
        assert_eq!(
            entries().await,
            [
                ("a".to_owned(), "old a".to_owned()),
                ("b".to_owned(), "old b".to_owned())
            ]
        );
        assert_eq!(
            store::inspect_source(&pool, "owner", "calendar")
                .await
                .unwrap()
                .0
                .status,
            store::SourceStatus::Stale
        );

        let lease = due().await;
        script.steps.lock().unwrap().extend([
            (Some("next-one"), None, Err(SyncError::Gone), false),
            (
                None,
                None,
                Ok(page(vec![event("a", "rebuilt")], None, Some("next-two"))),
                true,
            ),
        ]);
        run_claimed(&pool, "owner", "calendar", &lease, &script)
            .await
            .unwrap();
        assert_eq!(token().await.as_deref(), Some("next-two"));
        assert_eq!(entries().await, [("a".to_owned(), "rebuilt".to_owned())]);
        assert_eq!(
            store::inspect_source(&pool, "owner", "calendar")
                .await
                .unwrap()
                .0
                .status,
            store::SourceStatus::Ok
        );

        let lease = due().await;
        script.steps.lock().unwrap().push_back((
            Some("next-two"),
            None,
            Ok(page(
                vec![Change::Cancelled("a".into()), event("c", "fresh")],
                None,
                Some("next-three"),
            )),
            false,
        ));
        run_claimed(&pool, "owner", "calendar", &lease, &script)
            .await
            .unwrap();
        assert_eq!(token().await.as_deref(), Some("next-three"));
        assert_eq!(entries().await, [("c".to_owned(), "fresh".to_owned())]);

        let lease = due().await;
        script.steps.lock().unwrap().push_back((
            Some("next-three"),
            None,
            Ok(page(vec![event("c", "fresh")], None, Some("next-four"))),
            false,
        ));
        run_claimed(&pool, "owner", "calendar", &lease, &script)
            .await
            .unwrap();
        assert_eq!(token().await.as_deref(), Some("next-four"));
        assert_eq!(entries().await, [("c".to_owned(), "fresh".to_owned())]);
        sqlx::query("NOTIFY adk_dashboard, 'end'")
            .execute(&pool)
            .await
            .unwrap();
        let (mut notices, mut complete) = (0, false);
        for _ in 0..10 {
            let notification =
                tokio::time::timeout(std::time::Duration::from_secs(5), listener.recv())
                    .await
                    .unwrap()
                    .unwrap();
            if notification.payload() == "end" {
                complete = true;
                break;
            }
            let event: Value = serde_json::from_str(notification.payload()).unwrap();
            assert_eq!(event["topic"], "calendar");
            notices += 1;
        }
        assert!(complete);
        assert_eq!(notices, 2);

        let lease = due().await;
        sqlx::query("UPDATE google_calendar_sync SET lease_until=NOW()-INTERVAL '1 second' WHERE owner_id='owner' AND calendar_id='calendar'")
            .execute(&pool).await.unwrap();
        let current = due().await;
        assert_ne!(current.id, lease.id);
        assert!(
            !store::commit(
                &pool,
                "owner",
                "calendar",
                &lease,
                true,
                &store::Batch {
                    events: vec![],
                    cancelled: vec![],
                    token: "wrong".to_owned()
                }
            )
            .await
            .unwrap()
        );
        assert_eq!(token().await.as_deref(), Some("next-four"));
        assert_eq!(entries().await, [("c".to_owned(), "fresh".to_owned())]);
        assert_eq!(
            store::inspect_source(&pool, "other", "calendar")
                .await
                .unwrap()
                .0
                .status,
            store::SourceStatus::Unavailable
        );
        assert!(script.steps.lock().unwrap().is_empty());
        sqlx::query("UPDATE user_sessions SET revoked_at=now() WHERE token_hash=$1")
            .bind(&session.hash)
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            store::claim(&pool, "owner", "another-calendar", &session.hash)
                .await
                .unwrap()
                .is_none()
        );
        drop(listener);
        drop(script);
        pool.close().await;
        drop(pool);
        fixture.drop().await;
    }

    #[tokio::test]
    async fn reminders_command_is_durable_and_conflicts_preserve_device_pg() {
        use crate::db::my_tasks::{
            self, DeviceList, DeviceSnapshot, DeviceTask, Failure, Outcome, Patch, SyncFailure,
            TaskFields,
        };
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let owner = "42";
        let lists = vec![DeviceList {
            id: "list-fixture".into(),
            name: "fixture".into(),
        }];
        my_tasks::ingest_snapshot(
            &pool,
            owner,
            DeviceSnapshot {
                lists: lists.clone(),
                tasks: vec![],
            },
        )
        .await
        .unwrap();
        let fields = TaskFields {
            list_id: lists[0].id.clone(),
            title: "pending fixture".into(),
            notes: String::new(),
            due_at: None,
            completed: false,
        };
        let accepted = my_tasks::create(&pool, owner, "u_owner", "once", fields.clone())
            .await
            .unwrap()
            .unwrap();
        let replayed = my_tasks::create(&pool, owner, "u_owner", "once", fields.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(accepted.id, replayed.id);
        assert_eq!(accepted.sync_state, "pending");
        let page = my_tasks::page(&pool, owner, "fixture-mac", None, None, None, 51)
            .await
            .unwrap();
        assert_eq!(page.tasks.len(), 1);
        assert!(!page.fresh);
        sqlx::query("INSERT INTO worker_nodes(instance_id,capabilities,last_heartbeat_at) VALUES('fixture-mac','{\"reminders\":true}',NOW())")
            .execute(&pool).await.unwrap();
        assert!(
            !my_tasks::page(&pool, owner, "fixture-mac", None, None, None, 51)
                .await
                .unwrap()
                .fresh
        );
        let mut bridge_lease = pool.begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(my_tasks::WORKER_LOCK)
            .execute(&mut *bridge_lease)
            .await
            .unwrap();
        assert!(
            my_tasks::page(&pool, owner, "fixture-mac", None, None, None, 51)
                .await
                .unwrap()
                .fresh
        );
        bridge_lease.rollback().await.unwrap();

        assert!(
            my_tasks::page(&pool, "other-owner", "fixture-mac", None, None, None, 51)
                .await
                .unwrap()
                .tasks
                .is_empty()
        );
        let command = my_tasks::pending_claim(&pool, owner)
            .await
            .unwrap()
            .unwrap();
        assert!(!command.recovering);
        let recovering = my_tasks::pending_claim(&pool, owner)
            .await
            .unwrap()
            .unwrap();
        assert!(recovering.recovering);
        assert_eq!(command.id, recovering.id);
        let remote = DeviceTask {
            id: "device-fixture".into(),
            list_id: lists[0].id.clone(),
            title: fields.title.clone(),
            notes: String::new(),
            due_at: None,
            completed: false,
            completed_at: None,
            modified_at: None,
            marker: Some(command.id.to_string()),
        };
        my_tasks::settle_command(
            &pool,
            owner,
            &recovering,
            Outcome::Applied(Some(remote.clone())),
        )
        .await
        .unwrap();
        my_tasks::settle_command(
            &pool,
            owner,
            &recovering,
            Outcome::Applied(Some(remote.clone())),
        )
        .await
        .unwrap();
        assert!(
            my_tasks::pending_claim(&pool, owner)
                .await
                .unwrap()
                .is_none()
        );
        my_tasks::ingest_snapshot(
            &pool,
            owner,
            DeviceSnapshot {
                lists: lists.clone(),
                tasks: vec![remote.clone()],
            },
        )
        .await
        .unwrap();
        let synced = my_tasks::page(&pool, owner, "fixture-mac", None, None, None, 51)
            .await
            .unwrap()
            .tasks
            .remove(0);
        assert_eq!(synced.sync_state, "synced");
        assert_eq!(synced.revision, accepted.revision + 1);
        let sync_before: (String, chrono::DateTime<chrono::Utc>) =
            sqlx::query_as("SELECT xmin::text,as_of FROM my_task_sync WHERE owner_id=$1")
                .bind(owner)
                .fetch_one(&pool)
                .await
                .unwrap();
        let row_before: String =
            sqlx::query_scalar("SELECT xmin::text FROM my_tasks WHERE owner_id=$1 AND id=$2")
                .bind(owner)
                .bind(synced.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        let list_before: String =
            sqlx::query_scalar("SELECT xmin::text FROM my_task_lists WHERE owner_id=$1")
                .bind(owner)
                .fetch_one(&pool)
                .await
                .unwrap();
        my_tasks::ingest_snapshot(
            &pool,
            owner,
            DeviceSnapshot {
                lists: lists.clone(),
                tasks: vec![remote.clone()],
            },
        )
        .await
        .unwrap();
        let sync_after: (String, chrono::DateTime<chrono::Utc>) =
            sqlx::query_as("SELECT xmin::text,as_of FROM my_task_sync WHERE owner_id=$1")
                .bind(owner)
                .fetch_one(&pool)
                .await
                .unwrap();
        let row_after: String =
            sqlx::query_scalar("SELECT xmin::text FROM my_tasks WHERE owner_id=$1 AND id=$2")
                .bind(owner)
                .bind(synced.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        let list_after: String =
            sqlx::query_scalar("SELECT xmin::text FROM my_task_lists WHERE owner_id=$1")
                .bind(owner)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(sync_before, sync_after);
        assert_eq!(row_before, row_after);
        assert_eq!(list_before, list_after);
        assert_eq!(
            my_tasks::page(&pool, owner, "fixture-mac", None, None, None, 51)
                .await
                .unwrap()
                .tasks[0]
                .revision,
            synced.revision
        );
        assert!(matches!(
            my_tasks::change(
                &pool,
                owner,
                "u_owner",
                synced.id,
                accepted.revision,
                Some(Patch {
                    completed: Some(true),
                    ..Default::default()
                })
            )
            .await
            .unwrap(),
            Err(Failure::Conflict(_))
        ));
        let changed = my_tasks::change(
            &pool,
            owner,
            "u_owner",
            synced.id,
            synced.revision,
            Some(Patch {
                completed: Some(true),
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(changed.sync_state, "pending");
        let update = my_tasks::pending_claim(&pool, owner)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(update.baseline.as_ref(), Some(&remote));
        let mut on_device = remote.clone();
        on_device.title = "changed on device fixture".into();
        my_tasks::ingest_snapshot(
            &pool,
            owner,
            DeviceSnapshot {
                lists: lists.clone(),
                tasks: vec![on_device.clone()],
            },
        )
        .await
        .unwrap();
        assert!(
            my_tasks::page(&pool, owner, "fixture-mac", None, None, None, 51)
                .await
                .unwrap()
                .tasks[0]
                .fields
                .completed
        );
        my_tasks::settle_command(
            &pool,
            owner,
            &update,
            Outcome::ChangedOnDevice(on_device.clone()),
        )
        .await
        .unwrap();
        let conflict = my_tasks::page(&pool, owner, "fixture-mac", None, None, None, 51)
            .await
            .unwrap()
            .tasks
            .remove(0);
        assert_eq!(conflict.fields.title, on_device.title);
        assert!(!conflict.fields.completed);
        assert_eq!(conflict.sync_state, "failed");
        assert_eq!(conflict.sync_error, Some(SyncFailure::ChangedOnDevice));
        assert!(
            my_tasks::pending_claim(&pool, owner)
                .await
                .unwrap()
                .is_none()
        );
        my_tasks::change(
            &pool,
            owner,
            "u_owner",
            conflict.id,
            conflict.revision,
            Some(Patch {
                title: Some("unobserved edit".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .unwrap();
        let unconfirmed_update = my_tasks::pending_claim(&pool, owner)
            .await
            .unwrap()
            .unwrap();
        my_tasks::settle_command(&pool, owner, &unconfirmed_update, Outcome::Indeterminate)
            .await
            .unwrap();
        my_tasks::ingest_snapshot(
            &pool,
            owner,
            DeviceSnapshot {
                lists: lists.clone(),
                tasks: vec![on_device.clone()],
            },
        )
        .await
        .unwrap();
        let observed = my_tasks::page(&pool, owner, "fixture-mac", None, None, None, 51)
            .await
            .unwrap()
            .tasks
            .remove(0);
        assert_eq!(observed.fields.title, on_device.title);
        assert_eq!(
            observed.sync_error,
            Some(SyncFailure::UnconfirmedDeviceChange)
        );
        assert!(
            my_tasks::pending_claim(&pool, owner)
                .await
                .unwrap()
                .is_none()
        );
        let deleting = my_tasks::change(
            &pool,
            owner,
            "u_owner",
            observed.id,
            observed.revision,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(deleting.sync_state, "pending");
        let delete = my_tasks::pending_claim(&pool, owner)
            .await
            .unwrap()
            .unwrap();
        let after_crash = my_tasks::pending_claim(&pool, owner)
            .await
            .unwrap()
            .unwrap();
        assert!(after_crash.recovering);
        assert_eq!(delete.id, after_crash.id);
        my_tasks::settle_command(&pool, owner, &after_crash, Outcome::Applied(None))
            .await
            .unwrap();
        let mut shifted = on_device.clone();
        shifted.id = "new-local-id".into();
        my_tasks::ingest_snapshot(
            &pool,
            owner,
            DeviceSnapshot {
                lists: lists.clone(),
                tasks: vec![shifted],
            },
        )
        .await
        .unwrap();
        let visible = my_tasks::page(&pool, owner, "fixture-mac", None, None, None, 51)
            .await
            .unwrap()
            .tasks;
        assert_eq!(visible.len(), 2);
        let failed = visible.iter().find(|row| row.id == deleting.id).unwrap();
        assert_eq!(
            failed.sync_error,
            Some(SyncFailure::UnconfirmedDeviceChange)
        );
        assert!(
            my_tasks::pending_claim(&pool, owner)
                .await
                .unwrap()
                .is_none()
        );
        my_tasks::ingest_snapshot(
            &pool,
            owner,
            DeviceSnapshot {
                lists: lists.clone(),
                tasks: vec![on_device.clone()],
            },
        )
        .await
        .unwrap();
        let verified = my_tasks::page(&pool, owner, "fixture-mac", None, None, None, 51)
            .await
            .unwrap()
            .tasks
            .remove(0);
        my_tasks::change(
            &pool,
            owner,
            "u_owner",
            verified.id,
            verified.revision,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        let delete = my_tasks::pending_claim(&pool, owner)
            .await
            .unwrap()
            .unwrap();
        assert!(!delete.recovering);
        my_tasks::settle_command(&pool, owner, &delete, Outcome::Applied(None))
            .await
            .unwrap();
        assert!(
            my_tasks::page(&pool, owner, "fixture-mac", None, None, None, 51)
                .await
                .unwrap()
                .tasks
                .is_empty()
        );
        let uncertain = my_tasks::create(&pool, owner, "u_owner", "uncertain", fields)
            .await
            .unwrap()
            .unwrap();
        let first = my_tasks::pending_claim(&pool, owner)
            .await
            .unwrap()
            .unwrap();
        let crashed = my_tasks::pending_claim(&pool, owner)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.id, crashed.id);
        assert!(crashed.recovering);
        my_tasks::settle_command(&pool, owner, &crashed, Outcome::Indeterminate)
            .await
            .unwrap();
        let rows = my_tasks::page(&pool, owner, "fixture-mac", None, None, None, 51)
            .await
            .unwrap()
            .tasks;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, uncertain.id);
        assert_eq!(
            rows[0].sync_error,
            Some(SyncFailure::UnconfirmedDeviceChange)
        );
        assert!(
            my_tasks::pending_claim(&pool, owner)
                .await
                .unwrap()
                .is_none()
        );
        let mut delayed = remote;
        delayed.id = "device-delayed".into();
        delayed.marker = Some(first.id.to_string());
        my_tasks::ingest_snapshot(
            &pool,
            owner,
            DeviceSnapshot {
                lists,
                tasks: vec![delayed],
            },
        )
        .await
        .unwrap();
        let recovered = my_tasks::page(&pool, owner, "fixture-mac", None, None, None, 51)
            .await
            .unwrap()
            .tasks;
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].id, uncertain.id);
        assert!(
            my_tasks::pending_claim(&pool, owner)
                .await
                .unwrap()
                .is_none()
        );
        pool.close().await;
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
