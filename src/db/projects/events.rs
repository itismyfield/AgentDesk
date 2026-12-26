use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::error::Result;

const PAGE: i64 = 200;

#[derive(Clone, Copy, Debug)]
pub struct Place<'a> {
    pub project: &'a str,
    pub item: Option<Uuid>,
    pub run: Option<Uuid>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectEvent"))]
pub struct Event {
    pub seq: i64,
    pub item_uid: Option<Uuid>,
    pub run_id: Option<Uuid>,
    pub kind: String,
    pub actor: String,
    pub payload: Value,
    pub created_at: DateTime<Utc>,
}

pub async fn record(
    conn: &mut PgConnection,
    at: Place<'_>,
    kind: &str,
    actor: &str,
    payload: Value,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO project_events (project_id, item_uid, run_id, kind, actor, payload)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(at.project)
    .bind(at.item)
    .bind(at.run)
    .bind(kind)
    .bind(actor)
    .bind(payload)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn list(
    pool: &PgPool,
    project: &str,
    kind: Option<&str>,
    after: i64,
) -> Result<Vec<Event>> {
    let rows: Vec<Json<Event>> = sqlx::query_scalar(
        "SELECT to_jsonb(e) FROM project_events e
         WHERE project_id = $1 AND ($2::TEXT IS NULL OR kind = $2) AND seq > $3
         ORDER BY seq LIMIT $4",
    )
    .bind(project)
    .bind(kind)
    .bind(after)
    .bind(PAGE)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|row| row.0).collect())
}

pub async fn pending_rules(db: &mut PgConnection, id: &str, guard: bool) -> Result<Vec<Value>> {
    Ok(sqlx::query_scalar(
        "SELECT r.payload || jsonb_build_object('actor',r.actor) FROM project_events r
         WHERE r.project_id=$1 AND r.kind='rule_review' AND NOT EXISTS (
             SELECT 1 FROM project_events a WHERE a.project_id=$1 AND a.kind='rule_answer'
             AND a.payload->>'review'=r.payload->>'review')
         UNION ALL
         SELECT a.payload || jsonb_build_object('chosen',e.option_ordinals[1]-1,'actor',coalesce(e.actor_user_id,a.actor))
         FROM project_events a JOIN decision_requests q ON q.request_id=(a.payload->>'request')::uuid
         LEFT JOIN decision_input_events e ON e.request_id=q.request_id AND e.kind='selection'
         WHERE a.project_id=$1 AND a.kind='rule_answer'
           AND CASE WHEN $2 THEN e.request_id IS NULL AND q.closed_at IS NULL AND q.forum_deleted_at IS NULL
                    ELSE e.request_id IS NOT NULL END AND NOT EXISTS (
             SELECT 1 FROM project_events f WHERE f.project_id=$1 AND f.kind='rule_selected'
             AND f.payload->>'review'=a.payload->>'review')").bind(id).bind(guard).fetch_all(db).await?)
}
