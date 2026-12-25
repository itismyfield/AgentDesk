use axum::{
    Extension, Json,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;

use super::personal_site::{Site, revalidated};
use super::request_actor::{OriginRule, RequestActor, SignedIn, resolve, same_origin, signed_in};
use super::respond::{
    cursor_position, database_unavailable, default_limit, next_cursor, page_limit, refusal,
    strict_body, strict_query,
};
use crate::db::calendar::{self, Actor, Entry, Failure, Fields, Position, Range, Selection};
use crate::db::integration_sync::{Source as SourceState, SourceStatus};
use crate::error::{AppError, AppResult, ErrorCode};

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(super) struct CalendarEntryPage {
    entries: Vec<Entry>,
    next_cursor: Option<String>,
    sources: CalendarSources,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
struct CalendarSources {
    manual: SourceState,
    release_note: SourceState,
    google: SourceState,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(super) struct CalendarEntryResponse {
    entry: Entry,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(super) struct CalendarEntryDeleted {
    deleted: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    Manual,
    Google,
    ReleaseNote,
}

impl Source {
    fn name(&self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Google => "google",
            Self::ReleaseNote => "release_note",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ListQuery {
    from: String,
    to: String,
    workspace_id: Option<String>,
    source: Option<Source>,
    #[serde(default = "default_limit")]
    limit: i64,
    cursor: Option<String>,
}

fn date(raw: &str) -> AppResult<NaiveDate> {
    NaiveDate::parse_from_str(raw, "%Y-%m-%d")
        .ok()
        .filter(|value| raw.len() == 10 && value.format("%Y-%m-%d").to_string() == raw)
        .ok_or_else(|| invalid("invalid_time_range"))
}

pub(super) async fn list(
    State(site): State<Site>,
    headers: HeaderMap,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> AppResult<Response> {
    let query = strict_query(query)?;
    let from = date(&query.from)?;
    let to = date(&query.to)?;
    if !(1..=92).contains(&(to - from).num_days()) {
        return Err(invalid("invalid_time_range"));
    }
    let limit = page_limit(query.limit)?;
    let pool = site.dashboard.pool()?;
    let user = signed_in(&site.dashboard, &headers).await?;
    let config = &site.config;
    let is_owner = user.as_ref().is_some_and(|user| {
        user.is_owner
            && config
                .discord
                .owner_id
                .is_some_and(|owner| user.user.discord_user_id == owner.to_string())
    });
    let google = config
        .integrations
        .google_calendar
        .as_ref()
        .filter(|google| {
            is_owner
                && user
                    .as_ref()
                    .is_some_and(|user| user.user.discord_user_id == google.owner_id)
        });
    let source = query.source.as_ref().map(Source::name);
    let scope = json!([
        "calendar",
        from,
        to,
        query.workspace_id,
        source,
        google.map(|google| (&google.owner_id, &google.calendar_id))
    ]);
    let after: Option<Position> = cursor_position(&scope, query.cursor.as_deref())?;
    let range = Range {
        from,
        to,
        workspace: query.workspace_id.as_deref(),
        after: after.as_ref(),
        limit,
    };
    let includes = |name| source.is_none_or(|value| value == name);
    let mut tx = pool
        .begin_with(crate::db::decisions::inbox::SNAPSHOT)
        .await
        .map_err(database_unavailable)?;
    let mut rows = Vec::new();
    if includes("manual") {
        rows.extend(
            calendar::entries(&mut tx, Selection::Manual, &range)
                .await
                .map_err(database_unavailable)?,
        );
    }
    if includes("release_note") {
        rows.extend(
            calendar::entries(&mut tx, Selection::ReleaseNote, &range)
                .await
                .map_err(database_unavailable)?,
        );
    }
    let read_google = includes("google") && range.workspace.is_none();
    if let Some(google) = google.filter(|_| read_google) {
        rows.extend(
            calendar::entries(
                &mut tx,
                Selection::Google {
                    owner: &google.owner_id,
                    calendar: &google.calendar_id,
                },
                &range,
            )
            .await
            .map_err(database_unavailable)?,
        );
    }
    let (google_status, needs_sync) = if !is_owner
        || (config.integrations.google_calendar.is_some() && google.is_none())
    {
        (SourceStatus::Restricted.into(), false)
    } else if let Some(google) = google {
        crate::db::integration_sync::inspect_source(&mut *tx, &google.owner_id, &google.calendar_id)
            .await
            .map_err(database_unavailable)?
    } else {
        (SourceStatus::Disabled.into(), false)
    };
    tx.commit().await.map_err(database_unavailable)?;
    if let Some(google) = google.filter(|_| read_google && needs_sync)
        && let Some(token) = super::request_actor::session_token(&headers)
    {
        crate::services::google_calendar::request_sync(
            pool,
            google,
            crate::db::user_sessions::hash(token),
        );
    }
    rows.sort_by(|a, b| {
        a.sort_at
            .cmp(&b.sort_at)
            .then_with(|| a.entry.id.cmp(&b.entry.id))
    });
    let next_cursor = next_cursor(&mut rows, limit, &scope, |row| json!(row.position()));
    let entries: Vec<_> = rows.into_iter().map(|row| row.entry).collect();
    let response = revalidated(
        &headers,
        CalendarEntryPage {
            entries,
            next_cursor,
            sources: CalendarSources {
                manual: SourceStatus::Ok.into(),
                release_note: SourceStatus::Ok.into(),
                google: google_status,
            },
        },
    )?;
    Ok(match user {
        Some(session) => session.answer(response),
        None => response,
    })
}

fn provided<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    idempotency_key: Option<String>,
    expected_revision: Option<i64>,
    #[serde(default, deserialize_with = "provided")]
    title: Option<String>,
    #[serde(default, deserialize_with = "provided")]
    description: Option<String>,
    #[serde(default, deserialize_with = "provided")]
    all_day: Option<bool>,
    #[serde(default, deserialize_with = "provided")]
    starts_at: Option<Option<DateTime<Utc>>>,
    #[serde(default, deserialize_with = "provided")]
    ends_at: Option<Option<DateTime<Utc>>>,
    #[serde(default, deserialize_with = "provided")]
    start_date: Option<Option<NaiveDate>>,
    #[serde(default, deserialize_with = "provided")]
    end_date: Option<Option<NaiveDate>>,
    #[serde(default, deserialize_with = "provided")]
    time_zone: Option<Option<String>>,
    #[serde(default, deserialize_with = "provided")]
    workspace_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "provided")]
    project_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "provided")]
    url: Option<Option<String>>,
}

fn invalid(reason: &'static str) -> AppError {
    refusal(
        StatusCode::UNPROCESSABLE_ENTITY,
        ErrorCode::Validation,
        reason,
        reason,
    )
}

fn missing() -> AppError {
    AppError::not_found("calendar entry not found").with_context("reason", "entry_not_found")
}

fn refused(failure: Failure) -> AppError {
    match failure {
        Failure::Storage(error) => database_unavailable(error),
        Failure::Encoding => AppError::internal("calendar entry encoding failed"),
        Failure::Missing => missing(),
        Failure::Conflict { expected, current } => {
            AppError::conflict("calendar entry revision changed; reload before retrying")
                .with_context("reason", "entry_revision_conflict")
                .with_context("expected_revision", expected)
                .with_context("current_revision", current)
        }
        Failure::Idempotency => AppError::conflict("idempotency key already used")
            .with_context("reason", "idempotency_conflict"),
        Failure::Invalid(reason) => invalid(reason),
    }
}

fn invalid_body() -> AppError {
    AppError::bad_request("invalid calendar entry request").with_context("reason", "invalid_body")
}

impl Change {
    fn apply(self, mut fields: Fields, config: &crate::config::Config) -> AppResult<Fields> {
        if let Some(title) = self.title {
            fields.title = title;
        }
        if let Some(description) = self.description {
            fields.description = description;
        }
        let all_day = self.all_day.unwrap_or_else(|| {
            if self.start_date.as_ref().is_some_and(Option::is_some)
                || self.end_date.as_ref().is_some_and(Option::is_some)
            {
                true
            } else if self.starts_at.as_ref().is_some_and(Option::is_some)
                || self.ends_at.as_ref().is_some_and(Option::is_some)
            {
                false
            } else {
                fields.all_day
            }
        });
        if fields.all_day != all_day {
            fields.starts_at = None;
            fields.ends_at = None;
            fields.start_date = None;
            fields.end_date = None;
        }
        fields.all_day = all_day;
        if let Some(value) = self.starts_at {
            fields.starts_at = value;
        }
        if let Some(value) = self.ends_at {
            fields.ends_at = value;
        }
        if let Some(value) = self.start_date {
            fields.start_date = value;
        }
        if let Some(value) = self.end_date {
            fields.end_date = value;
        }
        if let Some(value) = self.time_zone {
            fields.time_zone = value;
        }
        if let Some(value) = self.workspace_id {
            fields.workspace_id = value;
        }
        if let Some(value) = self.project_id {
            fields.project_id = value;
        }
        if let Some(value) = self.url {
            fields.url = value;
        }
        if fields.title.trim().is_empty()
            || fields.title.len() > 4096
            || fields.description.len() > 1024 * 1024
            || [fields.workspace_id.as_deref(), fields.project_id.as_deref()]
                .into_iter()
                .flatten()
                .any(|id| id.trim().is_empty() || id.len() > 512)
            || fields.url.as_ref().is_some_and(|url| url.len() > 4096)
        {
            return Err(invalid_body());
        }
        let valid = if fields.all_day {
            fields.starts_at.is_none()
                && fields.ends_at.is_none()
                && fields
                    .start_date
                    .zip(fields.end_date)
                    .is_some_and(|(a, b)| a < b)
        } else {
            fields.start_date.is_none()
                && fields.end_date.is_none()
                && fields
                    .starts_at
                    .zip(fields.ends_at)
                    .is_some_and(|(a, b)| a < b)
        };
        if !valid {
            return Err(invalid("invalid_time_range"));
        }
        if fields
            .time_zone
            .as_deref()
            .is_some_and(|zone| zone.parse::<chrono_tz::Tz>().is_err())
        {
            return Err(invalid("invalid_time_range"));
        }
        if fields
            .workspace_id
            .as_ref()
            .is_some_and(|workspace| !config.workspaces.contains_key(workspace))
        {
            return Err(invalid("invalid_workspace"));
        }
        if fields.url.as_deref().is_some_and(|url| {
            !(url.starts_with('/') && !url.starts_with("//") && !url.contains('\\'))
                && !url::Url::parse(url)
                    .ok()
                    .is_some_and(|parsed| matches!(parsed.scheme(), "https" | "http"))
        }) {
            return Err(invalid_body());
        }
        Ok(fields)
    }
}

async fn author(
    site: &Site,
    origin: &OriginRule,
    headers: &HeaderMap,
) -> AppResult<(Actor, Option<Box<SignedIn>>)> {
    match resolve(&site.dashboard, headers).await? {
        RequestActor::Agent(id) => Ok((
            Actor {
                kind: "agent",
                id,
                verified: false,
            },
            None,
        )),
        RequestActor::User(user) => {
            same_origin(origin, headers)?;
            Ok((
                Actor {
                    kind: "user",
                    id: user.user.user_id.clone(),
                    verified: true,
                },
                Some(user),
            ))
        }
    }
}

fn id(raw: &str) -> AppResult<i64> {
    if raw.starts_with("google:") || raw.starts_with("release_note:") {
        return Err(invalid("source_read_only"));
    }
    raw.strip_prefix("manual:")
        .and_then(|value| {
            value
                .parse::<i64>()
                .ok()
                .filter(|id| *id > 0 && id.to_string() == value)
        })
        .ok_or_else(missing)
}

fn response(status: StatusCode, value: impl Serialize, user: Option<Box<SignedIn>>) -> Response {
    let response = (status, Json(value)).into_response();
    match user {
        Some(session) => (*session).answer(response),
        None => response,
    }
}

pub(super) async fn create(
    State(site): State<Site>,
    Extension(origin): Extension<OriginRule>,
    headers: HeaderMap,
    body: Result<Json<Change>, JsonRejection>,
) -> AppResult<Response> {
    let (actor, user) = author(&site, &origin, &headers).await?;
    let mut change = strict_body(body)?;
    let key = change
        .idempotency_key
        .take()
        .filter(|key| !key.trim().is_empty() && key.len() <= 512)
        .ok_or_else(invalid_body)?;
    if change.expected_revision.is_some() {
        return Err(invalid_body());
    }
    let config = crate::config::snapshot().unwrap_or_else(|| site.config.clone());
    let fields = change.apply(
        Fields {
            time_zone: Some("Asia/Seoul".into()),
            ..Fields::default()
        },
        &config,
    )?;
    let entry = calendar::create(site.dashboard.pool()?, fields, &key, &actor)
        .await
        .map_err(refused)?;
    Ok(response(
        StatusCode::CREATED,
        CalendarEntryResponse { entry },
        user,
    ))
}

pub(super) async fn patch(
    State(site): State<Site>,
    Extension(origin): Extension<OriginRule>,
    headers: HeaderMap,
    Path(raw): Path<String>,
    body: Result<Json<Change>, JsonRejection>,
) -> AppResult<Response> {
    let (actor, user) = author(&site, &origin, &headers).await?;
    let mut change = strict_body(body)?;
    let expected = change
        .expected_revision
        .take()
        .filter(|revision| *revision > 0)
        .ok_or_else(invalid_body)?;
    if change.idempotency_key.is_some() {
        return Err(invalid_body());
    }
    let config = crate::config::snapshot().unwrap_or_else(|| site.config.clone());
    let entry = calendar::patch(
        site.dashboard.pool()?,
        id(&raw)?,
        expected,
        &actor,
        |fields| change.apply(fields, &config),
    )
    .await
    .map_err(refused)??;
    Ok(response(
        StatusCode::OK,
        CalendarEntryResponse { entry },
        user,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Deletion {
    expected_revision: i64,
}

pub(super) async fn delete(
    State(site): State<Site>,
    Extension(origin): Extension<OriginRule>,
    headers: HeaderMap,
    Path(raw): Path<String>,
    query: Result<Query<Deletion>, QueryRejection>,
) -> AppResult<Response> {
    let (actor, user) = author(&site, &origin, &headers).await?;
    let expected = strict_query(query)?.expected_revision;
    if expected <= 0 {
        return Err(invalid_body());
    }
    let deleted = calendar::delete(site.dashboard.pool()?, id(&raw)?, expected, &actor)
        .await
        .map_err(refused)?;
    Ok(response(
        StatusCode::OK,
        CalendarEntryDeleted { deleted },
        user,
    ))
}
