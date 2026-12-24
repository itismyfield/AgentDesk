use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgConnection, PgPool, Postgres, QueryBuilder};

use crate::error::{AppError, AppResult, ErrorCode};
use axum::http::StatusCode;

#[derive(Clone, Debug, Default, PartialEq, Serialize, sqlx::FromRow)]
pub struct Fields {
    pub title: String,
    pub description: String,
    pub all_day: bool,
    pub starts_at: Option<DateTime<Utc>>,
    pub ends_at: Option<DateTime<Utc>>,
    pub start_date: Option<NaiveDate>,
    pub end_date: Option<NaiveDate>,
    pub time_zone: Option<String>,
    pub workspace_id: Option<String>,
    pub project_id: Option<String>,
    pub url: Option<String>,
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct Entry {
    pub id: String,
    pub source: String,
    pub editable: bool,
    pub revision: Option<i64>,
    #[serde(flatten)]
    #[sqlx(flatten)]
    pub fields: Fields,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Position(pub DateTime<Utc>, pub String);

#[derive(sqlx::FromRow)]
pub struct Listed {
    #[sqlx(flatten)]
    pub entry: Entry,
    pub sort_at: DateTime<Utc>,
}

impl Listed {
    pub fn position(&self) -> Position {
        Position(self.sort_at, self.entry.id.clone())
    }
}

#[derive(Clone, Copy)]
pub enum Selection<'a> {
    Manual,
    ReleaseNote,
    Google { owner: &'a str, calendar: &'a str },
}

pub struct Range<'a> {
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub workspace: Option<&'a str>,
    pub after: Option<&'a Position>,
    pub limit: usize,
}

macro_rules! manual_columns {
    () => {
        "'manual:' || id::TEXT AS id, 'manual'::TEXT AS source, true AS editable,
         revision, title, description, all_day, starts_at, ends_at,
         start_date, end_date, time_zone, workspace_id, project_id, url, updated_at"
    };
}

pub async fn entries(
    conn: &mut PgConnection,
    selection: Selection<'_>,
    range: &Range<'_>,
) -> Result<Vec<Listed>, sqlx::Error> {
    let mut query = QueryBuilder::<Postgres>::new("WITH items AS (");
    match selection {
        Selection::Manual => {
            query.push(concat!(
                "SELECT ",
                manual_columns!(),
                " FROM calendar_manual_entries WHERE deleted_at IS NULL"
            ));
            if let Some(workspace) = range.workspace {
                query.push(" AND workspace_id = ").push_bind(workspace);
            }
        }
        Selection::ReleaseNote => {
            if range.workspace.is_some() {
                return Ok(vec![]);
            }
            query.push(
                "SELECT 'release_note:' || id::TEXT AS id, 'release_note'::TEXT AS source,
                 false AS editable, NULL::BIGINT AS revision, title, ''::TEXT AS description,
                 true AS all_day, NULL::TIMESTAMPTZ AS starts_at, NULL::TIMESTAMPTZ AS ends_at,
                 period_end AS start_date, period_end + 1 AS end_date,
                 'Asia/Seoul'::TEXT AS time_zone, NULL::TEXT AS workspace_id,
                 NULL::TEXT AS project_id, '/api/release-notes/' || id::TEXT AS url,
                 updated_at FROM release_notes",
            );
        }
        Selection::Google { owner, calendar } => {
            if range.workspace.is_some() {
                return Ok(vec![]);
            }
            query
                .push(
                    "SELECT 'google:' || event_id AS id, 'google'::TEXT AS source,
                 false AS editable, NULL::BIGINT AS revision, title, description,
                 start_date IS NOT NULL AS all_day, starts_at, ends_at, start_date, end_date,
                 time_zone, NULL::TEXT AS workspace_id, NULL::TEXT AS project_id, url,
                 updated_at FROM google_calendar_events WHERE owner_id = ",
                )
                .push_bind(owner)
                .push(" AND calendar_id = ")
                .push_bind(calendar);
        }
    }
    query
        .push(
            "), dated AS (
         SELECT *, COALESCE(starts_at, start_date::TIMESTAMP AT TIME ZONE 'Asia/Seoul') AS sort_at,
                   COALESCE(ends_at, end_date::TIMESTAMP AT TIME ZONE 'Asia/Seoul') AS sort_end
         FROM items)
         SELECT * FROM dated WHERE sort_at < (",
        )
        .push_bind(range.to)
        .push("::DATE::TIMESTAMP AT TIME ZONE 'Asia/Seoul') AND sort_end > (")
        .push_bind(range.from)
        .push("::DATE::TIMESTAMP AT TIME ZONE 'Asia/Seoul')");
    if let Some(after) = range.after {
        query
            .push(" AND (sort_at, id COLLATE \"C\") > (")
            .push_bind(after.0)
            .push(", ")
            .push_bind(&after.1)
            .push("::TEXT COLLATE \"C\")");
    }
    query
        .push(" ORDER BY sort_at, id COLLATE \"C\" LIMIT ")
        .push_bind(range.limit as i64 + 1);
    query.build_query_as::<Listed>().fetch_all(conn).await
}

#[derive(Clone, Serialize)]
pub struct Actor {
    pub kind: &'static str,
    pub id: String,
    pub verified: bool,
}

pub fn storage(_: sqlx::Error) -> AppError {
    AppError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::Database,
        "database unavailable",
    )
    .with_context("reason", "database_unavailable")
}

pub fn invalid(reason: &'static str) -> AppError {
    AppError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        ErrorCode::Validation,
        reason,
    )
    .with_context("reason", reason)
}

fn missing() -> AppError {
    AppError::not_found("calendar entry not found").with_context("reason", "entry_not_found")
}

fn conflict(expected: i64, actual: i64) -> AppError {
    AppError::conflict("calendar entry revision changed; reload before retrying")
        .with_context("reason", "entry_revision_conflict")
        .with_context("expected_revision", expected)
        .with_context("current_revision", actual)
}

async fn resolve_project(conn: &mut PgConnection, fields: &mut Fields) -> AppResult<()> {
    if let Some(project) = &fields.project_id {
        let workspace: String =
            sqlx::query_scalar("SELECT workspace_id FROM projects WHERE id = $1 FOR SHARE")
                .bind(project)
                .fetch_optional(conn)
                .await
                .map_err(storage)?
                .ok_or_else(|| invalid("invalid_project"))?;
        if fields
            .workspace_id
            .as_ref()
            .is_some_and(|given| given != &workspace)
        {
            return Err(invalid("invalid_workspace"));
        }
        fields.workspace_id = Some(workspace);
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
struct ExistingCreate {
    #[sqlx(flatten)]
    entry: Entry,
    create_digest: String,
    deleted_at: Option<DateTime<Utc>>,
}

pub async fn create(
    pool: &PgPool,
    mut fields: Fields,
    key: &str,
    actor: &Actor,
) -> AppResult<Entry> {
    let digest = blake3::hash(
        &serde_json::to_vec(&fields)
            .map_err(|_| AppError::internal("calendar entry encoding failed"))?,
    )
    .to_hex()
    .to_string();
    let mut tx = pool.begin().await.map_err(storage)?;
    resolve_project(&mut tx, &mut fields).await?;
    let inserted = sqlx::query_as::<_, Entry>(concat!(
        "INSERT INTO calendar_manual_entries (
            title, description, all_day, starts_at, ends_at, start_date, end_date,
            time_zone, workspace_id, project_id, url,
            creator_kind, creator_id, idempotency_key, create_digest, actor
         ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)
         ON CONFLICT (creator_kind, creator_id, idempotency_key) DO NOTHING RETURNING ",
        manual_columns!()
    ))
    .bind(&fields.title)
    .bind(&fields.description)
    .bind(fields.all_day)
    .bind(fields.starts_at)
    .bind(fields.ends_at)
    .bind(fields.start_date)
    .bind(fields.end_date)
    .bind(&fields.time_zone)
    .bind(&fields.workspace_id)
    .bind(&fields.project_id)
    .bind(&fields.url)
    .bind(actor.kind)
    .bind(&actor.id)
    .bind(key)
    .bind(&digest)
    .bind(json!(actor))
    .fetch_optional(&mut *tx)
    .await
    .map_err(storage)?;
    let entry = if let Some(entry) = inserted {
        entry
    } else {
        let existing = sqlx::query_as::<_, ExistingCreate>(concat!(
            "SELECT ",
            manual_columns!(),
            ", create_digest, deleted_at FROM calendar_manual_entries
             WHERE creator_kind = $1 AND creator_id = $2 AND idempotency_key = $3"
        ))
        .bind(actor.kind)
        .bind(&actor.id)
        .bind(key)
        .fetch_one(&mut *tx)
        .await
        .map_err(storage)?;
        if existing.create_digest != digest || existing.deleted_at.is_some() {
            return Err(AppError::conflict("idempotency key already used")
                .with_context("reason", "idempotency_conflict"));
        }
        existing.entry
    };
    tx.commit().await.map_err(storage)?;
    Ok(entry)
}

async fn locked(tx: &mut PgConnection, id: i64, expected: i64) -> AppResult<Entry> {
    let entry = sqlx::query_as::<_, Entry>(concat!(
        "SELECT ",
        manual_columns!(),
        " FROM calendar_manual_entries WHERE id = $1 AND deleted_at IS NULL FOR UPDATE"
    ))
    .bind(id)
    .fetch_optional(tx)
    .await
    .map_err(storage)?
    .ok_or_else(missing)?;
    let revision = entry.revision.expect("manual entry revision");
    if expected != revision {
        return Err(conflict(expected, revision));
    }
    Ok(entry)
}

pub async fn patch(
    pool: &PgPool,
    id: i64,
    expected: i64,
    actor: &Actor,
    change: impl FnOnce(Fields) -> AppResult<Fields>,
) -> AppResult<Entry> {
    let mut tx = pool.begin().await.map_err(storage)?;
    let entry = locked(&mut tx, id, expected).await?;
    let mut fields = change(entry.fields.clone())?;
    resolve_project(&mut tx, &mut fields).await?;
    if entry.fields == fields {
        tx.commit().await.map_err(storage)?;
        return Ok(entry);
    }
    let entry = sqlx::query_as::<_, Entry>(concat!(
        "UPDATE calendar_manual_entries SET
         title=$2, description=$3, all_day=$4, starts_at=$5, ends_at=$6,
         start_date=$7, end_date=$8, time_zone=$9, workspace_id=$10, project_id=$11,
         url=$12, actor=$13, revision=revision+1, updated_at=NOW() WHERE id=$1 RETURNING ",
        manual_columns!()
    ))
    .bind(id)
    .bind(&fields.title)
    .bind(&fields.description)
    .bind(fields.all_day)
    .bind(fields.starts_at)
    .bind(fields.ends_at)
    .bind(fields.start_date)
    .bind(fields.end_date)
    .bind(&fields.time_zone)
    .bind(&fields.workspace_id)
    .bind(&fields.project_id)
    .bind(&fields.url)
    .bind(json!(actor))
    .fetch_one(&mut *tx)
    .await
    .map_err(storage)?;

    tx.commit().await.map_err(storage)?;
    Ok(entry)
}

pub async fn delete(pool: &PgPool, id: i64, expected: i64, actor: &Actor) -> AppResult<String> {
    let mut tx = pool.begin().await.map_err(storage)?;
    locked(&mut tx, id, expected).await?;
    let entry = sqlx::query_as::<_, Entry>(concat!(
        "UPDATE calendar_manual_entries SET deleted_at=NOW(), updated_at=NOW(),
         actor=$2, revision=revision+1 WHERE id=$1 RETURNING ",
        manual_columns!()
    ))
    .bind(id)
    .bind(json!(actor))
    .fetch_one(&mut *tx)
    .await
    .map_err(storage)?;

    tx.commit().await.map_err(storage)?;
    Ok(entry.id)
}
