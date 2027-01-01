use sqlx::{PgConnection, PgPool};

use super::error::Result;
use super::phases::{listed, moved_at, open_choice, person_wait_pattern};

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Notice {
    pub what: String,
    pub key: String,
    pub title: String,
    pub stage: Option<String>,
    pub place: Option<String>,
    pub post: bool,
    pub wake: bool,
}

pub async fn pending(
    conn: &mut PgConnection,
    project: &str,
    quiet_minutes: i64,
) -> Result<Vec<Notice>> {
    let rows = sqlx::query_as(listed!(
        "NULL",
        concat!(
        ", since AS (
             SELECT COALESCE(max(seq), 0) AS seq, COALESCE(max(created_at), '-infinity') AS at
             FROM project_events WHERE project_id = $1 AND kind = 'notices_started'),
         fresh AS (
             SELECT e.* FROM project_events e, since
             WHERE e.project_id = $1 AND e.kind IN ('item_merged', 'run_changed') AND e.seq > since.seq
               AND e.created_at > NOW() - INTERVAL '7 days'),
         mine AS (
             SELECT * FROM listed WHERE project_id = $1 AND eval IS NULL
               AND (status IN ('ready', 'waiting', 'running', 'needs_decision', 'failed')
                    OR uid IN (SELECT item_uid FROM fresh))),
         facts AS (
             SELECT 'merged' AS what, 'merged:' || (e.payload->>'url') AS key, i.title,
                 NULL::uuid AS run, NULL AS stage_id, e.payload->>'url' AS place, NULL::timestamptz AS since
             FROM fresh e JOIN mine i ON i.uid = e.item_uid WHERE e.kind = 'item_merged'
             UNION ALL
             SELECT next.what, 'failed:' || r.id, i.title, r.id, r.stage_id, NULL, NULL
             FROM fresh e JOIN stage_runs r ON r.id = e.run_id JOIN mine i ON i.uid = e.item_uid
             CROSS JOIN LATERAL (SELECT
                 i.status = 'failed' OR EXISTS (SELECT FROM stage_runs n WHERE n.item_uid = i.uid
                     AND n.kind = 'limit' AND n.state <> 'settled') AS ended,
                 EXISTS (SELECT FROM stage_runs n WHERE n.item_uid = i.uid AND n.kind = 'work'
                     AND (n.outcome IN ('failed', 'errored') OR n.outcome = 'stopped' AND n.verdict->>'choice' IS NULL)
                     AND n.settled_at > r.settled_at) AS later,
                 EXISTS (SELECT FROM stage_runs n WHERE n.item_uid = i.uid AND n.kind = 'work'
                     AND n.id <> r.id AND n.revoked_at IS NULL AND n.reserved_at >= r.settled_at) AS newer) s
             CROSS JOIN LATERAL (SELECT CASE
                 WHEN s.ended AND NOT s.later THEN 'gave_up' WHEN s.newer THEN 'retrying'
                 WHEN s.ended THEN 'gave_up' ELSE 'failed' END AS what) next
             WHERE e.kind = 'run_changed' AND e.payload->>'state' = 'settled'
               AND e.payload->'was'->>0 IS DISTINCT FROM 'settled'
               AND (e.payload->>'outcome' IN ('failed', 'errored')
                    OR e.payload->>'outcome' = 'stopped' AND r.verdict->>'choice' IS NULL)
               AND r.kind = 'work' AND r.executor->>'type' <> 'decision' AND r.revoked_at IS NULL
               AND (next.what <> 'failed' OR r.settled_at < NOW() - INTERVAL '1 minute')
             UNION ALL
             SELECT 'person', 'ask:' || d.request_id, i.title, r.id, r.stage_id, post.url, NULL
             FROM mine i JOIN decision_requests d ON d.request_id::text = i.waiting->>'decision_request_id'
             JOIN stage_runs r ON r.id = d.stage_run_id CROSS JOIN since
             LEFT JOIN LATERAL (
                 SELECT 'https://discord.com/channels/' || f.guild_id || '/' || p.forum_thread_id
                     || '/' || p.forum_message_id AS url
                 FROM decision_publication_status p JOIN decision_forums f ON f.forum_id = p.forum_id
                 WHERE p.request_id = d.request_id AND p.state = 'disabled' AND f.state = 'ready'
                   AND f.guild_id ~ '^[0-9]+$' AND p.forum_thread_id ~ '^[0-9]+$' AND p.forum_message_id ~ '^[0-9]+$') post ON true
             WHERE d.created_at > since.at
               AND (post.url IS NOT NULL OR d.created_at < NOW() - INTERVAL '1 minute')
             UNION ALL
             SELECT 'person', concat_ws(':', 'ask', r.id, i.choice_url), i.title, r.id, r.stage_id, i.choice_url, NULL
             FROM mine i JOIN stage_runs r ON r.id = i.pending_run
             WHERE i.pending->>'reason' = 'user_reply'
             UNION ALL
             SELECT 'stalled', 'stalled:' || r.id || ':' || floor(EXTRACT(EPOCH FROM quiet.since))::bigint,
                 i.title, r.id, r.stage_id, NULL, quiet.since
             FROM mine i JOIN stage_runs r ON r.item_uid = i.uid
             CROSS JOIN LATERAL (SELECT GREATEST(",
        moved_at!(),
        ", r.check_after, (r.evidence->>'waiting_until')::timestamptz) AS since) quiet
             WHERE r.state IN ('started', 'unknown') AND r.revoked_at IS NULL
               AND r.executor->>'type' = 'agent' AND r.evidence->>'turn_id' IS NOT NULL AND i.waiting IS NULL
               AND NOT COALESCE(r.verdict->'report'->>'status' = 'pending'
                   AND r.verdict->'report'->>'reason' ~* ",
        person_wait_pattern!(),
        ", false)
               AND NOT EXISTS (",
        open_choice!(),
        ")
               AND r.evidence->'cancel' IS DISTINCT FROM 'true'
               AND r.evidence->'paused' IS DISTINCT FROM 'true'
               AND quiet.since < NOW() - make_interval(mins => $2::bigint::int)
             UNION ALL
             SELECT 'stuck', 'stuck:' || r.id, i.title, r.id, r.stage_id, NULL, NULL
             FROM mine i JOIN stage_runs r ON r.item_uid = i.uid CROSS JOIN since
             WHERE r.revoked_at IS NULL AND r.stage_id <> '$budget'
               AND COALESCE(r.settled_at, r.reserved_at) > since.at
               AND (i.pause = 'failed' AND r.outcome = 'stopped' AND r.verdict->>'choice' IS NULL
                    OR r.kind = 'limit' AND r.state <> 'settled' AND (
                        EXISTS (SELECT FROM decision_requests d WHERE d.stage_run_id = r.id)
                        OR r.evidence->'limit_review'->>'thread' IS NOT NULL
                           AND r.evidence->'limit_review'->>'token' IS NULL)))
         SELECT * FROM (
             SELECT f.what, k.key, f.title, COALESCE((
                     SELECT s->>'name' FROM project_pipeline_revisions v,
                         jsonb_array_elements(v.definition->'stages') s
                     WHERE v.id = r.pipeline_revision_id AND s->>'id' = f.stage_id), f.stage_id) AS stage,
                 COALESCE(f.place, '<#' || (r.evidence->>'thread_id') || '>') AS place,
                 f.what <> 'stuck' AND NOT EXISTS (SELECT FROM message_outbox o
                     WHERE o.status NOT IN ('failed', 'cancelled')
                       AND (o.dedupe_key = k.key OR o.reason_code = 'project_item'
                            AND starts_with(o.dedupe_key, k.stall) AND o.created_at > f.since)) AS post,
                 p.wake_owner AND f.what IN ('stalled', 'stuck') AND NOT EXISTS (
                     SELECT FROM project_events w WHERE w.project_id = $1 AND w.kind = 'owner_woken'
                       AND (w.payload->>'key' = k.key
                            OR starts_with(w.payload->>'key', k.stall) AND w.created_at > f.since)) AS wake
             FROM facts f JOIN projects p ON p.id = $1 LEFT JOIN stage_runs r ON r.id = f.run
             CROSS JOIN LATERAL (SELECT 'project:' || $1 || ':' || f.key AS key,
                 'project:' || $1 || ':stalled:' || f.run || ':' AS stall) k) told
         WHERE post OR wake ORDER BY key")
    ))
    .bind(project)
    .bind(quiet_minutes)
    .fetch_all(conn)
    .await?;
    Ok(rows)
}

pub async fn silent_sessions(
    pool: &PgPool,
    node: &str,
) -> sqlx::Result<Vec<(String, String, String)>> {
    sqlx::query_as(
        "SELECT COALESCE(NULLIF(s.thread_channel_id, ''), s.channel_id), s.provider, s.hosted_execution->'owner'->>'logical_key' FROM sessions s
         WHERE s.instance_id = $1 AND s.closed_at IS NULL AND s.status = 'turn_active'
           AND (s.last_progress_at IS NULL OR s.last_progress_at < NOW() - INTERVAL '1 minute')
           AND s.hosted_execution->'owner'->>'logical_key' IS NOT NULL
           AND EXISTS (SELECT FROM stage_runs r
                       WHERE r.state <> 'settled' AND r.evidence->>'thread_id'
                           = COALESCE(NULLIF(s.thread_channel_id, ''), s.channel_id))",
    )
    .bind(node)
    .fetch_all(pool)
    .await
}
