use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgConnection, PgPool, Postgres, QueryBuilder};

#[derive(Clone, Debug, Default, PartialEq, Serialize, sqlx::FromRow)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "CalendarEntryFields"))]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "CalendarSourceName"))]
pub enum EntrySource {
    Manual,
    Google,
    ReleaseNote,
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "CalendarEntry"))]
pub struct Entry {
    pub id: String,
    pub source: EntrySource,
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
        .push("::DATE::TIMESTAMP AT TIME ZONE 'Asia/Seoul') AND GREATEST(sort_end, sort_at + INTERVAL '1 microsecond') > (")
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

#[derive(Debug)]
pub enum Failure {
    Storage(sqlx::Error),
    Encoding,
    Missing,
    Conflict { expected: i64, current: Option<i64> },
    Idempotency,
    Invalid(&'static str),
}

impl From<sqlx::Error> for Failure {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

async fn resolve_project(conn: &mut PgConnection, fields: &mut Fields) -> Result<(), Failure> {
    if let Some(project) = &fields.project_id {
        let workspace: String =
            sqlx::query_scalar("SELECT workspace_id FROM projects WHERE id = $1 FOR SHARE")
                .bind(project)
                .fetch_optional(conn)
                .await?
                .ok_or(Failure::Invalid("invalid_project"))?;
        if fields
            .workspace_id
            .as_ref()
            .is_some_and(|given| given != &workspace)
        {
            return Err(Failure::Invalid("invalid_workspace"));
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
) -> Result<Entry, Failure> {
    let digest = blake3::hash(&serde_json::to_vec(&fields).map_err(|_| Failure::Encoding)?)
        .to_hex()
        .to_string();
    let mut tx = pool.begin().await?;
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
    .await?;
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
        .await?;
        if existing.create_digest != digest || existing.deleted_at.is_some() {
            return Err(Failure::Idempotency);
        }
        existing.entry
    };
    tx.commit().await?;
    Ok(entry)
}

async fn locked(tx: &mut PgConnection, id: i64, expected: i64) -> Result<Entry, Failure> {
    let entry = sqlx::query_as::<_, Entry>(concat!(
        "SELECT ",
        manual_columns!(),
        " FROM calendar_manual_entries WHERE id = $1 AND deleted_at IS NULL FOR UPDATE"
    ))
    .bind(id)
    .fetch_optional(tx)
    .await?
    .ok_or(Failure::Missing)?;
    if entry.revision != Some(expected) {
        return Err(Failure::Conflict {
            expected,
            current: entry.revision,
        });
    }
    Ok(entry)
}

pub async fn patch<E>(
    pool: &PgPool,
    id: i64,
    expected: i64,
    actor: &Actor,
    change: impl FnOnce(Fields) -> Result<Fields, E>,
) -> Result<Result<Entry, E>, Failure> {
    let mut tx = pool.begin().await?;
    let entry = locked(&mut tx, id, expected).await?;
    let mut fields = match change(entry.fields.clone()) {
        Ok(fields) => fields,
        Err(refused) => return Ok(Err(refused)),
    };
    resolve_project(&mut tx, &mut fields).await?;
    if entry.fields == fields {
        tx.commit().await?;
        return Ok(Ok(entry));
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
    .await?;

    tx.commit().await?;
    Ok(Ok(entry))
}

pub async fn delete(
    pool: &PgPool,
    id: i64,
    expected: i64,
    actor: &Actor,
) -> Result<String, Failure> {
    let mut tx = pool.begin().await?;
    locked(&mut tx, id, expected).await?;
    let entry = sqlx::query_as::<_, Entry>(concat!(
        "UPDATE calendar_manual_entries SET deleted_at=NOW(), updated_at=NOW(),
         actor=$2, revision=revision+1 WHERE id=$1 RETURNING ",
        manual_columns!()
    ))
    .bind(id)
    .bind(json!(actor))
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(entry.id)
}
