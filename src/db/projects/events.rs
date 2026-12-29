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
    pending_reviews(db, id, guard, false).await
}

pub async fn pending_reviews(
    db: &mut PgConnection,
    id: &str,
    guard: bool,
    goals: bool,
) -> Result<Vec<Value>> {
    let rows: Vec<(Value, String, String, Vec<String>)> = sqlx::query_as(
        "WITH latest AS (
            SELECT DISTINCT ON (payload->>'review') payload,actor,kind FROM project_events
            WHERE project_id=$1 AND kind = ANY($3::text[])
            ORDER BY payload->>'review',seq DESC)
         SELECT r.payload || jsonb_build_object('actor',CASE WHEN $2 THEN r.actor ELSE coalesce(e.actor_user_id,r.actor) END,
                'chosen',coalesce(to_jsonb(o.option_key),to_jsonb(o.ordinal-1)),
                'token',CASE WHEN $4 THEN (SELECT s.payload->'token' FROM project_events s
                    WHERE s.project_id=$1 AND s.kind='goal_sent' AND s.payload->'review'=r.payload->'review') ELSE r.payload->'token' END,
                'proposals',CASE WHEN $2 OR e.request_id IS NULL THEN r.payload->'proposals' ELSE
                   (SELECT jsonb_agg(edit) FROM jsonb_array_elements(r.payload->'proposals') WITH ORDINALITY p(edit,pos)
                    WHERE CASE WHEN o.option_key IS NULL THEN pos=o.ordinal ELSE edit->>'key'=o.option_key END) END),
                CASE WHEN $4 THEN 'project-goal:' ELSE 'project-rule:' END || (r.payload->>'review'), r.actor, array_remove(ARRAY[r.payload->>'thread'],NULL)
         FROM latest r LEFT JOIN decision_requests q ON q.request_id=(r.payload->>'request')::uuid
         LEFT JOIN decision_input_events e ON e.request_id=q.request_id AND e.kind='selection' AND r.payload->'automatic'->0 IS NULL
         LEFT JOIN decision_options o ON o.request_id=q.request_id AND o.ordinal=e.option_ordinals[1]
         WHERE ($2 OR NOT EXISTS (
             SELECT 1 FROM project_items i JOIN jsonb_array_elements(r.payload->'automatic') a
             ON i.eval->>'batch'=a->>'batch' WHERE i.project_id=$1 AND i.status='running'))
           AND (r.kind IN ('rule_review','rule_proposed','goal_review')
           OR r.kind='rule_answer' AND (r.payload->'automatic'->0 IS NOT NULL OR e.request_id IS NOT NULL
              OR q.request_id IS NOT NULL AND q.closed_at IS NULL AND q.forum_deleted_at IS NULL
                 AND ($2 OR q.record_only AND q.request_ref=r.payload->>'review'
                      AND r.payload->'proposals'->0->>'path' ~ '^/stages/[0-9]+/run/brief$'
                      AND r.payload->'proposals'->1 IS NULL)))")
        .bind(id).bind(guard)
        .bind(if goals { vec!["goal_review","goal_answer"] } else { vec!["rule_review","rule_proposed","rule_answer","rule_selected"] })
        .bind(goals).fetch_all(&mut *db).await?;
    let mut pending = Vec::new();
    for (row, origin, actor, threads) in rows {
        let receipt = crate::db::turns::find_origin_receipt(&mut *db, &origin, &actor, &threads);
        if row["request"].is_string()
            || row["automatic"][0].is_object() && (!guard || row["proposals"][0].is_null())
            || receipt.await?.is_none() == guard
        {
            pending.push(row);
        }
    }
    Ok(pending)
}

pub async fn goals(
    db: &mut PgConnection,
    id: &str,
    goals: &[Value],
    pipeline: i64,
) -> Result<Vec<Value>> {
    if goals.is_empty() {
        return Ok(Vec::new());
    }
    let states: Vec<(Value,i64,Option<Value>)> = sqlx::query_as(
        "WITH goals AS (
            SELECT g,ord,COALESCE((SELECT max(seq) FROM project_events
                WHERE project_id=$1 AND kind='goal_reset' AND payload->'id'=g->'id'),0) AS epoch
            FROM jsonb_array_elements($2) WITH ORDINALITY t(g,ord))
         SELECT g,epoch,last.state FROM goals LEFT JOIN LATERAL (
            SELECT state FROM project_events e
            CROSS JOIN LATERAL jsonb_array_elements(COALESCE(e.payload->'goals',jsonb_build_array(e.payload))) state
            WHERE e.project_id=$1 AND e.kind IN ('goal_started','goal_measuring','goal_measured','goal_review',
                'goal_answer','goal_wait','goal_asked','goal_selected')
                AND state->'id'=g->'id' AND (state->>'epoch')::bigint=epoch
                AND (state->>'pipeline')::bigint<=$3
            ORDER BY (state->>'pipeline')::bigint DESC,e.seq DESC LIMIT 1) last ON true ORDER BY ord")
        .bind(id).bind(Json(goals)).bind(pipeline).fetch_all(db).await?;
    Ok(states
        .into_iter()
        .map(|(goal, epoch, state)| {
            let last = state.unwrap_or_default();
            if last["pipeline"] == pipeline {
                return last;
            }
            serde_json::json!({"goal":goal,"id":goal["id"],"pipeline":pipeline,
                "epoch":epoch,"phase":"new","done":0,"more":last["more"].as_u64().unwrap_or(0),
                "previous":last["measured"].as_f64().or_else(||last["previous"].as_f64())})
        })
        .collect())
}

pub async fn goal_posts(db: &mut PgConnection, id: &str) -> Result<Vec<Value>> {
    Ok(sqlx::query_scalar(
        "SELECT e.payload FROM project_events e WHERE project_id=$1 AND kind='goal_asked'
         AND NOT EXISTS (SELECT 1 FROM project_events s WHERE s.project_id=$1 AND s.kind='goal_selected'
             AND s.payload->'request'=e.payload->'request') ORDER BY seq")
        .bind(id).fetch_all(db).await?)
}
