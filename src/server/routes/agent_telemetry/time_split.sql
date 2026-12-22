WITH bounds AS (
    SELECT floor(extract(epoch FROM $2::timestamptz) * 1000) AS lo,
           floor(extract(epoch FROM $3::timestamptz) * 1000) AS hi
), candidate_turns AS (
    SELECT t.turn_id,
           floor(extract(epoch FROM t.started_at) * 1000) -
               CASE WHEN t.started_at = t.finished_at THEN greatest(t.duration_ms, 0) ELSE 0 END AS lo,
           floor(extract(epoch FROM t.finished_at) * 1000) AS hi
    FROM turns t
    WHERE t.finished_at > $2 AND (t.started_at < $3 OR
        (t.started_at = t.finished_at AND t.duration_ms > extract(epoch FROM (t.finished_at - $3)) * 1000))
      AND (t.agent_id = $1 OR (t.agent_id IS NULL AND (t.channel_id = ANY($4) OR t.thread_id = ANY($4))))
), runs AS (
    SELECT t.* FROM candidate_turns t, bounds b WHERE greatest(t.lo, b.lo) < least(t.hi, b.hi)
), events AS (
    SELECT t.lo, t.hi,
           CASE WHEN jsonb_typeof(e->'offset_ms') = 'number' THEN (e->>'offset_ms')::numeric END AS offset_ms,
           CASE WHEN jsonb_typeof(e->'exec_ms') = 'number' THEN (e->>'exec_ms')::numeric END AS exec_ms
    FROM runs t JOIN session_transcripts st USING (turn_id)
    CROSS JOIN LATERAL jsonb_array_elements(CASE WHEN jsonb_typeof(st.events_json) = 'array'
                                                 THEN st.events_json ELSE '[]'::jsonb END) e
    WHERE e->>'kind' = 'tool_use'
), tools AS (
    SELECT *, coalesce(offset_ms >= 0 AND exec_ms > 0 AND offset_ms = trunc(offset_ms)
                       AND exec_ms = trunc(exec_ms), false) AS timed FROM events
), decisions AS (
    SELECT floor(extract(epoch FROM created_at) * 1000) AS lo,
           floor(extract(epoch FROM coalesce(closed_at, $3)) * 1000) AS hi
    FROM decision_requests
    WHERE requester_agent_id = $1 AND NOT record_only AND created_at < $3 AND (closed_at IS NULL OR closed_at > $2)
), spans(kind, lo, hi) AS (
    SELECT 'tool', lo + offset_ms, least(hi, lo + offset_ms + exec_ms) FROM tools WHERE timed
    UNION ALL SELECT 'work', lo, hi FROM runs
    UNION ALL SELECT 'wait', lo, hi FROM decisions
    UNION ALL SELECT 'idle', floor(extract(epoch FROM created_at) * 1000),
                     floor(extract(epoch FROM coalesce(last_heartbeat, created_at)) * 1000)
    FROM sessions WHERE agent_id = $1 AND created_at < $3 AND coalesce(last_heartbeat, created_at) > $2
), clipped AS (
    SELECT kind, greatest(s.lo, b.lo) AS lo, least(s.hi, b.hi) AS hi FROM spans s, bounds b
), edges AS (
    SELECT kind, edge.* FROM clipped CROSS JOIN LATERAL (VALUES (lo, 1), (hi, -1)) AS edge(at_ms, delta)
    WHERE lo < hi
), segments AS (
    SELECT lead(at_ms) OVER w - at_ms AS ms,
           CASE WHEN sum(sum(delta) FILTER (WHERE kind = 'tool')) OVER w > 0 THEN 'tool'
                WHEN sum(sum(delta) FILTER (WHERE kind = 'work')) OVER w > 0 THEN 'work'
                WHEN sum(sum(delta) FILTER (WHERE kind = 'wait')) OVER w > 0 THEN 'wait'
                WHEN sum(sum(delta) FILTER (WHERE kind = 'idle')) OVER w > 0 THEN 'idle' END AS winner
    FROM edges GROUP BY at_ms WINDOW w AS (ORDER BY at_ms)
)
SELECT coalesce(sum(ms) FILTER (WHERE winner = 'work'), 0)::bigint AS working_ms,
       coalesce(sum(ms) FILTER (WHERE winner = 'tool'), 0)::bigint AS tool_calls_ms,
       coalesce(sum(ms) FILTER (WHERE winner = 'wait'), 0)::bigint AS waiting_human_ms,
       coalesce(sum(ms) FILTER (WHERE winner = 'idle'), 0)::bigint AS idle_ms,
       (SELECT count(*) FROM runs) AS turns_count,
       (SELECT count(*) FROM tools WHERE timed) AS tool_timed_count,
       (SELECT count(*) FROM tools WHERE NOT timed) AS tool_untimed_count,
       (SELECT count(*) FROM decisions) AS decisions_count
FROM segments
