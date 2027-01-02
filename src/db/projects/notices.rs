use chrono::{DateTime, Utc};
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::error::Result;
use super::phases::{listed, moved_at, open_choice, person_wait_pattern};
use crate::domain::pipeline::{Returned, WaitReason};

pub const PRESTART_MINUTES: i32 = 15;

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Notice {
    pub what: String,
    pub key: String,
    pub uid: Uuid,
    pub since: Option<DateTime<Utc>>,
    pub title: String,
    pub stage: Option<String>,
    pub item: String,
    pub pr: Option<String>,
    pub decision: Option<String>,
    pub thread: Option<String>,
    pub wait_reason: Option<Json<WaitReason>>,
    pub removed: Option<Json<Vec<(String, String)>>>,
    pub returned: Option<Json<Returned>>,
    pub reason: Option<String>,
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
             WHERE e.project_id = $1 AND (e.kind IN ('item_merged', 'run_changed')
                   OR e.kind = 'item_status' AND e.payload->>'status' IN ('cancelled', 'failed')
                   OR e.kind IN ('item_changed', 'item_waiting') AND e.payload ? 'blocked') AND e.seq > since.seq
               AND e.created_at > NOW() - INTERVAL '7 days'),
         mine AS (
             SELECT * FROM listed WHERE project_id = $1 AND eval IS NULL
               AND (status IN ('ready', 'waiting', 'running', 'needs_decision', 'failed')
                    OR uid IN (SELECT item_uid FROM fresh))),
         tool_errors AS (
             SELECT r.id AS run FROM mine i JOIN stage_runs n ON n.item_uid = i.uid
             JOIN stage_runs r ON r.id = n.target_run_id
             WHERE n.kind = 'triage' AND n.state <> 'settled' AND n.revoked_at IS NULL
               AND n.executor->>'type' = 'decision' AND jsonb_typeof(n.input->'ask') = 'object'
               AND r.executor->>'type' = 'tool' AND r.outcome = 'errored'),
         run_facts AS (
             SELECT 'merged' AS what, 'merged:' || (e.payload->>'url') AS key, i.title, i.uid,
                 NULL::uuid AS run, NULL AS stage_id, e.payload->>'url' AS place, e.created_at AS since
             FROM fresh e JOIN mine i ON i.uid = e.item_uid WHERE e.kind = 'item_merged'
             UNION ALL
             (SELECT DISTINCT ON (i.uid) 'stopped', 'stopped:' || e.seq, i.title, i.uid,
                 NULL::uuid, NULL, NULL, e.created_at
              FROM fresh e JOIN mine i ON i.uid = e.item_uid
              WHERE e.kind = 'item_status' AND e.payload->>'status' = i.status
                AND i.pause IN ('cancelled', 'user_stopped')
              ORDER BY i.uid, e.seq DESC)
             UNION ALL
             SELECT next.what, 'failed:' || r.id, i.title, i.uid, r.id, r.stage_id, NULL,
                 COALESCE(r.started_at, r.reserved_at)
             FROM fresh e JOIN stage_runs r ON r.id = e.run_id JOIN mine i ON i.uid = e.item_uid
             CROSS JOIN LATERAL (SELECT
                 i.status = 'failed' OR EXISTS (SELECT FROM stage_runs n WHERE n.item_uid = i.uid
                     AND n.kind = 'limit' AND n.state <> 'settled')
                     OR EXISTS (SELECT FROM tool_errors t WHERE t.run = r.id) AS ended,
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
               AND i.status <> 'cancelled' AND i.pause IS DISTINCT FROM 'user_stopped'
               AND r.kind = 'work' AND r.executor->>'type' <> 'decision' AND r.revoked_at IS NULL
               AND (next.what <> 'failed' OR r.settled_at < NOW() - INTERVAL '1 minute')
             UNION ALL
             SELECT CASE WHEN e.payload->'blocked' = 'true' THEN 'unordered' ELSE 'released' END, 'released:' || r.id,
                 i.title, i.uid, r.id, r.stage_id, '<#' || (r.evidence->'limit_review'->>'thread') || '>', NULL
             FROM fresh e JOIN stage_runs r ON r.id = (e.payload->>'review')::uuid JOIN mine i ON i.uid = e.item_uid
             WHERE e.kind IN ('item_changed', 'item_waiting') AND jsonb_typeof(e.payload->'removed') = 'object'
               AND r.evidence->'limit_review'->>'origin' IS NOT NULL
               AND r.evidence->'limit_review'->>'escalation' IS NULL
             UNION ALL
             SELECT 'person', 'ask:' || d.request_id, i.title, i.uid, r.id, r.stage_id, post.url, NULL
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
             SELECT 'person', concat_ws(':', 'ask', r.id, i.choice_url), i.title, i.uid, r.id, r.stage_id, i.choice_url, NULL
             FROM mine i JOIN stage_runs r ON r.id = i.pending_run
             WHERE i.pending->>'reason' = 'user_reply'
             UNION ALL
             SELECT 'stalled', 'stalled:' || r.id || ':' || floor(EXTRACT(EPOCH FROM quiet.since))::bigint,
                 i.title, i.uid, r.id, r.stage_id, NULL, quiet.since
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
             SELECT 'stuck', 'stuck:' || r.id, i.title, i.uid, r.id, r.stage_id, NULL,
                 (SELECT max(COALESCE(n.started_at, n.reserved_at)) FROM stage_runs n WHERE n.item_uid = i.uid AND n.kind = 'work')
             FROM mine i JOIN stage_runs r ON r.item_uid = i.uid CROSS JOIN since
             WHERE r.revoked_at IS NULL AND r.stage_id <> '$budget'
               AND COALESCE(r.settled_at, r.reserved_at) > since.at
               AND (i.pause = 'failed' AND r.outcome = 'stopped' AND r.verdict->>'choice' IS NULL
                    OR (r.kind = 'limit' OR r.target_run_id IN (SELECT run FROM tool_errors)) AND r.state <> 'settled' AND (
                        EXISTS (SELECT FROM decision_requests d WHERE d.stage_run_id = r.id)
                        OR r.evidence->'limit_review'->>'thread' IS NOT NULL
                           AND r.evidence->'limit_review'->>'token' IS NULL))
             UNION ALL
             (SELECT DISTINCT ON (i.uid, r.stage_id) 'returned', 'returned:' || i.uid || ':' || r.stage_id,
                 i.title, i.uid, r.id, r.stage_id, NULL::text, NULL::timestamptz
             FROM mine i JOIN stage_runs r ON r.item_uid = i.uid
             WHERE i.status NOT IN ('done', 'failed', 'cancelled') AND r.started_at IS NOT NULL
               AND r.evidence ? 'returned' AND NOT EXISTS (SELECT FROM stage_runs n
                   WHERE n.item_uid = i.uid AND n.stage_id = r.stage_id AND n.instance_key = r.instance_key
                     AND n.kind = 'limit' AND jsonb_typeof(n.input->'ask'->'targets') IS DISTINCT FROM 'array'
                     AND n.attempt > (r.evidence->'returned'->>'after')::int)
             ORDER BY i.uid, r.stage_id, r.started_at)),
         facts AS (
             SELECT f.*, NULL::uuid AS item_revision, NULL::jsonb AS wait_reason FROM run_facts f
             UNION ALL
             SELECT 'prestart', 'prestart:' || jsonb_build_array(i.uid, w.stage, w.key, w.reason, w.since)::text,
                 i.title, i.uid, w.run, w.stage, NULL, NULL, i.pipeline_revision_id, to_jsonb(w.reason)
             FROM mine i CROSS JOIN LATERAL (
                 SELECT waiting.*, active.id AS run
                 FROM jsonb_to_recordset(i.status_reason->'waiting') AS waiting(stage text, key text, reason text, since bigint)
                 LEFT JOIN LATERAL (
                     SELECT r.id, r.started_at FROM stage_runs r
                     WHERE r.item_uid = i.uid AND r.stage_id = waiting.stage AND r.instance_key = waiting.key
                       AND r.state <> 'settled' AND r.revoked_at IS NULL
                     ORDER BY r.started_at NULLS LAST, r.reserved_at DESC, r.id LIMIT 1) active ON true
                 WHERE waiting.reason IN ('no_node', 'repo_unmapped', 'retry_after') AND active.started_at IS NULL
                   AND waiting.since < EXTRACT(EPOCH FROM NOW() - make_interval(mins => $3)) * 1000000
                 ORDER BY waiting.since, waiting.stage, waiting.key, waiting.reason LIMIT 1) w
             WHERE i.hold_condition IS NULL AND i.hold_reason IS NULL
               AND i.status IN ('ready', 'running', 'needs_decision'))
         SELECT * FROM (
             SELECT f.what, k.key, f.uid, f.since, f.title, COALESCE((
                     SELECT s->>'name' FROM project_pipeline_revisions v,
                         jsonb_array_elements(v.definition->'stages') s
                     WHERE v.id = COALESCE(r.pipeline_revision_id, f.item_revision, (
                         SELECT rev.id FROM project_pipeline_revisions rev WHERE f.what = 'prestart'
                           AND rev.project_id = p.id AND rev.revision = p.pipeline_revision))
                       AND s->>'id' = f.stage_id), f.stage_id) AS stage,
                 item.id AS item, CASE WHEN f.what = 'merged' THEN f.place ELSE item.pr_url END AS pr,
                 CASE WHEN f.what = 'person' THEN f.place END AS decision,
                 COALESCE(CASE WHEN f.what IN ('released', 'unordered') THEN f.place END,
                     '<#' || (r.evidence->>'thread_id') || '>',
                     (SELECT '<#' || (n.evidence->>'thread_id') || '>' FROM stage_runs n WHERE n.item_uid = f.uid
                        AND n.evidence->>'thread_id' IS NOT NULL ORDER BY n.reserved_at DESC, n.id LIMIT 1)) AS thread, f.wait_reason,
                 (SELECT jsonb_agg(jsonb_build_array(COALESCE(d.title, n.key), n.value) ORDER BY n.key)
                  FROM jsonb_each_text(CASE WHEN f.what IN ('released', 'unordered')
                      THEN r.evidence->'hold_review'->'needs' END) n
                  LEFT JOIN project_items d ON d.project_id = p.id AND d.id = n.key) AS removed,
                 CASE WHEN f.what = 'returned' THEN r.evidence->'returned' END AS returned,
                 CASE WHEN f.what = 'stopped' THEN COALESCE(
                     NULLIF(btrim(item.status_reason->>'cancelled'), ''),
                     NULLIF(btrim(item.status_reason->>'stopped'), ''), '중단 이유가 기록되지 않았어요')
                 WHEN f.what IN ('failed', 'gave_up', 'stuck') THEN COALESCE((
                     SELECT string_agg(NULLIF(btrim(why.reason), ''), '; ' ORDER BY fail.ord, why.ord)
                     FROM jsonb_array_elements(CASE WHEN jsonb_typeof(COALESCE(cause.failures, r.failures)) = 'array'
                         THEN COALESCE(cause.failures, r.failures) ELSE '[]'::jsonb END) WITH ORDINALITY fail(value, ord)
                     CROSS JOIN LATERAL jsonb_array_elements_text(CASE WHEN jsonb_typeof(fail.value->'reasons') = 'array'
                         THEN fail.value->'reasons' ELSE '[]'::jsonb END) WITH ORDINALITY why(reason, ord)),
                     NULLIF(btrim(COALESCE(cause.verdict, r.verdict)->'report'->>'reason'), ''),
                     NULLIF(btrim(COALESCE(cause.evidence, r.evidence)->>'error'), ''),
                     '실패 이유가 기록되지 않았어요') END AS reason,
                 NOT told.already AND CASE
                     WHEN f.what IN ('person', 'merged', 'stopped') THEN true WHEN f.what IN ('retrying', 'stuck') THEN false
                     WHEN NOT p.wake_owner THEN true
                     WHEN f.what = 'gave_up' AND item.pause IS DISTINCT FROM 'failed' AND NOT EXISTS (
                         SELECT FROM stage_runs n WHERE n.item_uid = f.uid AND n.state <> 'settled' AND n.revoked_at IS NULL
                           AND n.evidence->'limit_review'->>'thread' IS NOT NULL AND n.evidence->'limit_review'->>'token' IS NULL
                           AND NOT EXISTS (SELECT FROM decision_requests d WHERE d.stage_run_id = n.id)) THEN false
                     ELSE f.what IN ('gave_up', 'stalled', 'prestart') AND EXISTS (
                         SELECT FROM (SELECT terminal_confirmed_at AS at FROM turns
                                 WHERE consumed_origin_ids @> ARRAY['project-wake:' || woken.key]
                             UNION ALL SELECT terminal_confirmed_at FROM turns_archive
                                 WHERE consumed_origin_ids @> ARRAY['project-wake:' || woken.key]) turn
                         WHERE turn.at < NOW() - make_interval(mins => $2::bigint::int)) END AS post,
                 p.wake_owner AND woken.key IS NULL AND CASE
                     WHEN f.what IN ('stalled', 'stuck', 'prestart', 'returned') THEN true
                     WHEN f.what = 'gave_up' THEN item.pause IS NOT DISTINCT FROM 'failed' AND NOT told.already
                     ELSE f.what IN ('failed', 'released', 'unordered') AND NOT told.already END AS wake
             FROM facts f JOIN projects p ON p.id = $1 JOIN mine item ON item.uid = f.uid LEFT JOIN stage_runs r ON r.id = f.run
             LEFT JOIN LATERAL (
                 SELECT n.failures, n.verdict, n.evidence FROM stage_runs n
                 WHERE f.what = 'stuck' AND r.kind IN ('limit', 'triage') AND n.item_uid = f.uid
                   AND n.revoked_at IS NULL AND (n.id = r.target_run_id OR r.target_run_id IS NULL
                       AND n.stage_id = r.stage_id AND n.instance_key = r.instance_key
                       AND n.outcome IN ('failed', 'rejected', 'errored'))
                 ORDER BY n.settled_at DESC LIMIT 1) cause ON true
             CROSS JOIN LATERAL (SELECT 'project:' || $1 || ':' || f.key AS key,
                 'project:' || $1 || ':stalled:' || f.run || ':' AS stall) k
             LEFT JOIN LATERAL (
                 SELECT w.payload->>'key' AS key FROM project_events w
                 WHERE w.project_id = $1 AND w.kind = 'owner_woken'
                   AND (w.payload->>'key' = k.key OR w.payload->'with' ? k.key
                        OR w.created_at > f.since AND CASE
                            WHEN f.what = 'stalled' THEN strpos(w.payload::text, k.stall) > 0
                            WHEN f.what IN ('failed', 'gave_up', 'stuck') THEN w.item_uid = f.uid
                                AND w.payload::text ~ ':(failed|stuck|stalled):' END)
                 ORDER BY w.seq DESC LIMIT 1) woken ON true
             CROSS JOIN LATERAL (SELECT EXISTS (
                 SELECT FROM message_outbox o WHERE o.status NOT IN ('failed', 'cancelled')
                   AND (o.dedupe_key = k.key OR f.what = 'stalled' AND o.reason_code = 'project_item'
                        AND starts_with(o.dedupe_key, k.stall) AND o.created_at > f.since)
                 UNION ALL
                 SELECT FROM message_outbox o, jsonb_array_elements(o.session_notice->'items') WITH ORDINALITY t(item, n)
                 WHERE f.what = 'merged' AND o.reason_code = 'project_merges' AND t.item->>'key' = k.key
                   AND (o.status IN ('pending', 'processing', 'sent') OR t.n <= GREATEST(
                       (o.session_notice->>'posting')::int, (o.session_notice->>'shown')::int))) AS already) told) ready
         WHERE post OR wake ORDER BY CASE WHEN what = 'merged' THEN since END, key")
    ))
    .bind(project)
    .bind(quiet_minutes)
    .bind(PRESTART_MINUTES)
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
