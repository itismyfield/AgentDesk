use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "PersonalSourceStatus"))]
pub enum SourceStatus {
    Ok,
    Stale,
    Unavailable,
    Disabled,
    Restricted,
}

#[derive(Clone, Debug, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "PersonalSourceError"))]
pub struct SourceError {
    pub reason: &'static str,
    pub message: &'static str,
}

#[derive(Clone, Debug, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "PersonalSource"))]
pub struct Source {
    pub status: SourceStatus,
    pub as_of: Option<DateTime<Utc>>,
    pub error: Option<SourceError>,
}

impl From<SourceStatus> for Source {
    fn from(status: SourceStatus) -> Self {
        Self {
            status,
            as_of: None,
            error: None,
        }
    }
}

#[derive(Clone, Serialize, PartialEq, Eq)]
pub struct GoogleEvent {
    pub event_id: String,
    pub title: String,
    pub description: String,
    pub starts_at: Option<DateTime<Utc>>,
    pub ends_at: Option<DateTime<Utc>>,
    pub start_date: Option<NaiveDate>,
    pub end_date: Option<NaiveDate>,
    pub time_zone: Option<String>,
    pub url: Option<String>,
    pub updated_at: DateTime<Utc>,
}

pub struct Lease {
    pub id: Uuid,
    pub sync_token: Option<String>,
}

pub struct Batch {
    pub events: Vec<GoogleEvent>,
    pub cancelled: Vec<String>,
    pub token: String,
}

pub async fn claim(
    pool: &PgPool,
    owner: &str,
    calendar: &str,
    session_hash: &str,
) -> Result<Option<Lease>, sqlx::Error> {
    let id = Uuid::new_v4();
    let row = sqlx::query_scalar::<_, Option<String>>(
        "INSERT INTO google_calendar_sync(owner_id,calendar_id,checked_at,lease_id,lease_until)
         SELECT $1,$2,clock_timestamp(),$3,clock_timestamp()+INTERVAL '180 seconds'
         WHERE EXISTS (SELECT 1 FROM user_sessions s JOIN dashboard_users u ON u.id=s.user_id
             WHERE s.token_hash=$4 AND s.discord_user_id=$1 AND s.revoked_at IS NULL
             AND s.expires_at>clock_timestamp() AND u.role='owner')
         ON CONFLICT (owner_id,calendar_id) DO UPDATE
           SET checked_at=clock_timestamp(),lease_id=$3,lease_until=clock_timestamp()+INTERVAL '180 seconds'
         WHERE google_calendar_sync.checked_at < clock_timestamp()-INTERVAL '60 seconds'
           AND (google_calendar_sync.lease_until IS NULL OR google_calendar_sync.lease_until <= clock_timestamp())
         RETURNING sync_token",
    )
    .bind(owner)
    .bind(calendar)
    .bind(id)
    .bind(session_hash)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|sync_token| Lease { id, sync_token }))
}

pub async fn invalidate(
    pool: &PgPool,
    owner: &str,
    calendar: &str,
    lease: &Lease,
) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query(
        "UPDATE google_calendar_sync SET sync_token=NULL,error_reason='google_rebuilding'
         WHERE owner_id=$1 AND calendar_id=$2 AND lease_id=$3 AND lease_until > clock_timestamp()",
    )
    .bind(owner)
    .bind(calendar)
    .bind(lease.id)
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

pub async fn fail(
    pool: &PgPool,
    owner: &str,
    calendar: &str,
    lease: &Lease,
    reason: &'static str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE google_calendar_sync SET error_reason=$4,lease_id=NULL,lease_until=NULL,checked_at=clock_timestamp()
         WHERE owner_id=$1 AND calendar_id=$2 AND lease_id=$3 AND lease_until > clock_timestamp()",
    )
    .bind(owner)
    .bind(calendar)
    .bind(lease.id)
    .bind(reason)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn commit(
    pool: &PgPool,
    owner: &str,
    calendar: &str,
    lease: &Lease,
    full: bool,
    batch: &Batch,
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let fenced = sqlx::query_scalar::<_, bool>(
        "SELECT true FROM google_calendar_sync WHERE owner_id=$1 AND calendar_id=$2
         AND lease_id=$3 AND lease_until > clock_timestamp() FOR UPDATE",
    )
    .bind(owner)
    .bind(calendar)
    .bind(lease.id)
    .fetch_optional(&mut *tx)
    .await?;
    if fenced != Some(true) {
        return Ok(false);
    }
    if full {
        let ids: Vec<_> = batch.events.iter().map(|e| e.event_id.clone()).collect();
        sqlx::query(
            "DELETE FROM google_calendar_events WHERE owner_id=$1 AND calendar_id=$2
             AND NOT(event_id=ANY($3))",
        )
        .bind(owner)
        .bind(calendar)
        .bind(ids)
        .execute(&mut *tx)
        .await?;
    } else {
        sqlx::query(
            "DELETE FROM google_calendar_events WHERE owner_id=$1 AND calendar_id=$2 AND event_id=ANY($3)",
        )
        .bind(owner)
        .bind(calendar)
        .bind(&batch.cancelled)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO google_calendar_events AS g
         (owner_id,calendar_id,event_id,title,description,starts_at,ends_at,start_date,end_date,time_zone,url,updated_at)
         SELECT $1,$2,e.event_id,e.title,e.description,e.starts_at,e.ends_at,e.start_date,e.end_date,e.time_zone,e.url,e.updated_at
         FROM jsonb_to_recordset($3::jsonb) AS e(event_id text,title text,description text,starts_at timestamptz,ends_at timestamptz,start_date date,end_date date,time_zone text,url text,updated_at timestamptz)
         ON CONFLICT (owner_id,calendar_id,event_id) DO UPDATE SET
         title=EXCLUDED.title,description=EXCLUDED.description,starts_at=EXCLUDED.starts_at,
         ends_at=EXCLUDED.ends_at,start_date=EXCLUDED.start_date,end_date=EXCLUDED.end_date,
         time_zone=EXCLUDED.time_zone,url=EXCLUDED.url,updated_at=EXCLUDED.updated_at
         WHERE (g.title,g.description,g.starts_at,g.ends_at,g.start_date,g.end_date,g.time_zone,g.url,g.updated_at)
         IS DISTINCT FROM
         (EXCLUDED.title,EXCLUDED.description,EXCLUDED.starts_at,EXCLUDED.ends_at,EXCLUDED.start_date,EXCLUDED.end_date,EXCLUDED.time_zone,EXCLUDED.url,EXCLUDED.updated_at)",
    )
    .bind(owner)
    .bind(calendar)
    .bind(sqlx::types::Json(&batch.events))
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE google_calendar_sync
         SET sync_token=$3,checked_at=clock_timestamp(),synced_at=clock_timestamp(),error_reason=NULL,
         lease_id=NULL,lease_until=NULL WHERE owner_id=$1 AND calendar_id=$2",
    )
    .bind(owner)
    .bind(calendar)
    .bind(&batch.token)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

pub async fn inspect_source<'e>(
    executor: impl sqlx::Executor<'e, Database = sqlx::Postgres>,
    owner: &str,
    calendar: &str,
) -> Result<(Source, bool), sqlx::Error> {
    let row = sqlx::query_as::<_, (Option<DateTime<Utc>>, Option<String>, bool)>(
        "SELECT synced_at,
         CASE WHEN lease_until <= clock_timestamp() THEN 'google_unreachable'
              ELSE error_reason END,
         checked_at < clock_timestamp() - INTERVAL '60 seconds' AND
         (lease_until IS NULL OR lease_until <= clock_timestamp()) AS due
         FROM google_calendar_sync WHERE owner_id=$1 AND calendar_id=$2",
    )
    .bind(owner)
    .bind(calendar)
    .fetch_optional(executor)
    .await?;
    let (as_of, reason, due) = row.unwrap_or((None, None, true));
    let reason = reason
        .as_deref()
        .or_else(|| as_of.is_none().then_some("google_not_synced"));
    let status = match (reason, as_of.is_some()) {
        (Some(_), true) => SourceStatus::Stale,
        (Some(_), false) => SourceStatus::Unavailable,
        (None, _) => SourceStatus::Ok,
    };
    let error = reason.map(|reason| {
        let (reason, message) = match reason {
            "google_rebuilding" => (
                "google_rebuilding",
                "Google Calendar cache is being rebuilt",
            ),
            "google_auth_unavailable" => (
                "google_auth_unavailable",
                "Google Calendar read-only authorization unavailable",
            ),
            "google_invalid_response" => (
                "google_invalid_response",
                "Google Calendar returned an invalid response",
            ),
            "google_not_synced" => ("google_not_synced", "Google Calendar has not synced yet"),
            _ => ("google_unreachable", "Google Calendar unavailable"),
        };
        SourceError { reason, message }
    });
    Ok((
        Source {
            status,
            as_of,
            error,
        },
        due,
    ))
}
