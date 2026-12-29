LOCK TABLE session_transcripts, session_transcripts_archive, turns, turns_archive IN ACCESS EXCLUSIVE MODE;

ALTER TABLE turns
    ALTER COLUMN started_at DROP NOT NULL,
    ALTER COLUMN finished_at DROP NOT NULL,
    ALTER COLUMN channel_id DROP NOT NULL,
    ADD CONSTRAINT turns_execution_scope CHECK (
        (started_at IS NULL AND finished_at IS NULL AND terminal_outcome IS NULL)
        OR (started_at IS NOT NULL AND finished_at IS NOT NULL AND channel_id IS NOT NULL)
    );

CREATE INDEX turns_transcript_channel ON turns (COALESCE(thread_id, channel_id));
CREATE INDEX turns_transcript_session ON turns (session_key);
CREATE INDEX turns_archive_transcript_channel ON turns_archive (COALESCE(thread_id, channel_id));
CREATE INDEX turns_archive_transcript_agent ON turns_archive (agent_id);
CREATE INDEX transcript_owner ON session_transcripts (NULLIF(BTRIM(agent_id), ''));
CREATE INDEX turns_transcript_owner ON turns (NULLIF(BTRIM(agent_id), ''));
CREATE INDEX turns_archive_transcript_owner ON turns_archive (NULLIF(BTRIM(agent_id), ''));
CREATE INDEX archived_transcript_turn ON session_transcripts_archive (turn_id);

CREATE VIEW transcript_records AS
SELECT b.id, b.turn_id, b.session_key, b.channel_id, b.agent_id, b.provider, b.dispatch_id,
       b.user_message, b.assistant_message, b.events_json,
       COALESCE(a.duration_ms, t.duration_ms, b.duration_ms) AS duration_ms,
       b.created_at, b.channel_context, b.record_ids, b.xmin
FROM session_transcripts b
LEFT JOIN turns t ON t.turn_id = b.turn_id AND (b.agent_id IS NULL OR t.agent_id IS NULL OR b.agent_id = t.agent_id)
LEFT JOIN turns_archive a ON a.turn_id = b.turn_id AND (b.agent_id IS NULL OR a.agent_id IS NULL OR b.agent_id = a.agent_id)
WHERE num_nonnulls(b.session_key, b.channel_id, b.agent_id, b.provider, b.duration_ms) > 0
   OR (t.turn_id IS NULL AND a.turn_id IS NULL)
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

CREATE VIEW archived_transcript_records AS
SELECT b.id, b.turn_id, COALESCE(b.session_key, a.session_key, t.session_key) AS session_key,
       COALESCE(b.channel_id, a.thread_id, a.channel_id, t.thread_id, t.channel_id) AS channel_id,
       COALESCE(b.agent_id, a.agent_id, t.agent_id) AS agent_id,
       COALESCE(b.provider, a.provider, t.provider) AS provider, b.dispatch_id,
       b.user_message, b.assistant_message, b.events_json,
       COALESCE(a.duration_ms, t.duration_ms, b.duration_ms) AS duration_ms, b.created_at, b.archived_at
FROM session_transcripts_archive b
LEFT JOIN turns t ON t.turn_id = b.turn_id AND (b.agent_id IS NULL OR t.agent_id IS NULL OR b.agent_id = t.agent_id)
LEFT JOIN turns_archive a ON a.turn_id = b.turn_id AND (b.agent_id IS NULL OR a.agent_id IS NULL OR b.agent_id = a.agent_id);

CREATE FUNCTION adk_expire_transcript_context() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM turns WHERE turn_id = OLD.turn_id AND started_at IS NULL
      AND NOT EXISTS (SELECT FROM session_transcripts WHERE turn_id = OLD.turn_id)
      AND NOT EXISTS (SELECT FROM session_transcripts_archive WHERE turn_id = OLD.turn_id);
    RETURN NULL;
END;
$$;

CREATE TRIGGER adk_expire_transcript_context AFTER DELETE ON session_transcripts_archive
FOR EACH ROW EXECUTE FUNCTION adk_expire_transcript_context();

CREATE OR REPLACE FUNCTION adk_notify_stored_turn() RETURNS TRIGGER LANGUAGE plpgsql AS $$
BEGIN
    PERFORM adk_notify_dashboard('turn', NEW.turn_id, NULL, 'updated', NULL,
        jsonb_build_object('agent_id', agent_id, 'channel_id', channel_id, 'running', FALSE))
    FROM transcript_records WHERE id = NEW.id;
    RETURN NULL;
END;
$$;
