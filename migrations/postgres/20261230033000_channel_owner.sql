CREATE FUNCTION adk_latest_owner(kind text, channel text)
RETURNS TABLE (owner_instance_id text, generation bigint, status text)
LANGUAGE SQL STABLE ROWS 1 AS $$
    SELECT o.owner_instance_id, o.generation, o.status
    FROM intake_session_owners o
    WHERE o.provider = lower(btrim(kind)) AND o.raw_channel_id = btrim(channel)
    ORDER BY o.generation DESC LIMIT 1
$$;

CREATE FUNCTION adk_session_node(s sessions) RETURNS text LANGUAGE SQL STABLE AS $$
    SELECT CASE WHEN s.identity_kind = 'discord_channel' AND s.channel_id = s.thread_channel_id
        AND EXISTS (SELECT FROM external_threads WHERE thread_id = s.channel_id AND bind_state IS NOT NULL)
        THEN (SELECT CASE WHEN o.status = 'active' THEN o.owner_instance_id
                          WHEN o.status IS NULL THEN s.instance_id END
              FROM external_threads e LEFT JOIN adk_latest_owner(s.provider, s.channel_id) o ON TRUE
              WHERE e.thread_id = s.channel_id AND e.bind_state IN ('registered', 'managed'))
        ELSE s.instance_id END
$$;

CREATE OR REPLACE VIEW transcript_records AS
WITH partial AS NOT MATERIALIZED (
    SELECT b.*, b.xmin FROM session_transcripts b
    WHERE NULLIF(BTRIM(b.agent_id), '') IS NULL
      AND num_nonnulls(b.session_key, b.channel_id, b.agent_id, b.provider, b.duration_ms) > 0
)
SELECT b.id, b.turn_id, b.session_key, b.channel_id, b.agent_id, b.provider, b.dispatch_id,
       b.user_message, b.assistant_message, b.events_json,
       COALESCE(a.duration_ms, t.duration_ms, b.duration_ms) AS duration_ms,
       b.created_at, b.channel_context, b.record_ids, b.xmin
FROM session_transcripts b
LEFT JOIN turns t ON t.turn_id = b.turn_id AND (NULLIF(BTRIM(b.agent_id), '') IS NULL OR t.agent_id IS NULL OR b.agent_id = t.agent_id)
LEFT JOIN turns_archive a ON a.turn_id = b.turn_id AND (NULLIF(BTRIM(b.agent_id), '') IS NULL OR a.agent_id IS NULL OR b.agent_id = a.agent_id)
WHERE NULLIF(BTRIM(b.agent_id), '') IS NOT NULL OR (t.turn_id IS NULL AND a.turn_id IS NULL)
UNION ALL
SELECT b.id, b.turn_id, b.session_key, b.channel_id, c.agent_id, b.provider, b.dispatch_id,
       b.user_message, b.assistant_message, b.events_json, COALESCE(c.duration_ms, b.duration_ms),
       b.created_at, b.channel_context, b.record_ids, b.xmin
FROM partial b JOIN turns c USING (turn_id)
WHERE NOT EXISTS (SELECT FROM turns_archive a WHERE a.turn_id = b.turn_id)
UNION ALL
SELECT b.id, b.turn_id, b.session_key, b.channel_id, c.agent_id, b.provider, b.dispatch_id,
       b.user_message, b.assistant_message, b.events_json, COALESCE(c.duration_ms, b.duration_ms),
       b.created_at, b.channel_context, b.record_ids, b.xmin
FROM partial b JOIN turns_archive c USING (turn_id)
UNION ALL
SELECT b.id, b.turn_id, t.session_key, COALESCE(t.thread_id, t.channel_id), t.agent_id, t.provider,
       b.dispatch_id, b.user_message, b.assistant_message, b.events_json, t.duration_ms,
       b.created_at, b.channel_context, b.record_ids, b.xmin
FROM session_transcripts b JOIN turns t USING (turn_id)
WHERE num_nonnulls(b.session_key, b.channel_id, b.agent_id, b.provider, b.duration_ms) = 0
  AND NOT EXISTS (SELECT FROM turns_archive a WHERE a.turn_id = b.turn_id)
UNION ALL
SELECT b.id, b.turn_id, a.session_key, COALESCE(a.thread_id, a.channel_id), a.agent_id, a.provider,
       b.dispatch_id, b.user_message, b.assistant_message, b.events_json, a.duration_ms,
       b.created_at, b.channel_context, b.record_ids, b.xmin
FROM session_transcripts b JOIN turns_archive a USING (turn_id)
WHERE num_nonnulls(b.session_key, b.channel_id, b.agent_id, b.provider, b.duration_ms) = 0;
