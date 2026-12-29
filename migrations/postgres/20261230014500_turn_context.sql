ALTER TABLE turns
    ALTER COLUMN started_at DROP NOT NULL,
    ALTER COLUMN finished_at DROP NOT NULL,
    ALTER COLUMN channel_id DROP NOT NULL,
    ADD CONSTRAINT turns_execution_scope CHECK (
        (started_at IS NULL AND finished_at IS NULL AND terminal_outcome IS NULL)
        OR (started_at IS NOT NULL AND finished_at IS NOT NULL AND channel_id IS NOT NULL)
    );

ALTER TABLE session_transcripts RENAME TO transcript_bodies;
ALTER TABLE session_transcripts_archive RENAME TO archived_transcript_bodies;

CREATE VIEW transcript_turns AS
SELECT turn_id, session_key, COALESCE(thread_id, channel_id) AS channel_id, agent_id, provider, duration_ms
FROM turns_archive
UNION ALL
SELECT turn_id, session_key, COALESCE(thread_id, channel_id), agent_id, provider, duration_ms
FROM turns t WHERE NOT EXISTS (SELECT FROM turns_archive a WHERE a.turn_id = t.turn_id);

CREATE VIEW session_transcripts AS
SELECT b.id, b.turn_id, COALESCE(b.session_key, t.session_key) AS session_key,
       COALESCE(b.channel_id, t.channel_id) AS channel_id,
       COALESCE(b.agent_id, t.agent_id) AS agent_id,
       COALESCE(b.provider, t.provider) AS provider, b.dispatch_id,
       b.user_message, b.assistant_message, b.events_json,
       COALESCE(t.duration_ms, b.duration_ms) AS duration_ms, b.created_at,
       b.channel_context, b.record_ids, b.xmin
FROM transcript_bodies b LEFT JOIN transcript_turns t ON t.turn_id = b.turn_id
    AND (b.agent_id IS NULL OR t.agent_id IS NULL OR b.agent_id = t.agent_id);

CREATE VIEW session_transcripts_archive AS
SELECT b.id, b.turn_id, COALESCE(b.session_key, t.session_key) AS session_key,
       COALESCE(b.channel_id, t.channel_id) AS channel_id,
       COALESCE(b.agent_id, t.agent_id) AS agent_id,
       COALESCE(b.provider, t.provider) AS provider, b.dispatch_id,
       b.user_message, b.assistant_message, b.events_json,
       COALESCE(t.duration_ms, b.duration_ms) AS duration_ms, b.created_at, b.archived_at
FROM archived_transcript_bodies b LEFT JOIN transcript_turns t ON t.turn_id = b.turn_id
    AND (b.agent_id IS NULL OR t.agent_id IS NULL OR b.agent_id = t.agent_id);

CREATE INDEX archived_transcript_turn ON archived_transcript_bodies (turn_id);

ALTER VIEW session_transcripts ALTER COLUMN id SET DEFAULT nextval('session_transcripts_id_seq');
ALTER VIEW session_transcripts ALTER COLUMN created_at SET DEFAULT now();
ALTER VIEW session_transcripts ALTER COLUMN channel_context SET DEFAULT true;
ALTER VIEW session_transcripts_archive ALTER COLUMN archived_at SET DEFAULT now();

CREATE FUNCTION adk_store_transcript() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        DELETE FROM archived_transcript_bodies WHERE id = OLD.id;
        DELETE FROM turns WHERE turn_id = OLD.turn_id AND started_at IS NULL
          AND NOT EXISTS (SELECT FROM transcript_bodies WHERE turn_id = OLD.turn_id)
          AND NOT EXISTS (SELECT FROM archived_transcript_bodies WHERE turn_id = OLD.turn_id);
        RETURN OLD;
    END IF;
    IF TG_TABLE_NAME = 'session_transcripts_archive' THEN
        INSERT INTO archived_transcript_bodies
            (id, turn_id, session_key, channel_id, agent_id, provider, dispatch_id,
             user_message, assistant_message, events_json, duration_ms, created_at, archived_at)
        VALUES (NEW.id, NEW.turn_id, NEW.session_key, NEW.channel_id, NEW.agent_id, NEW.provider,
                NEW.dispatch_id, COALESCE(NEW.user_message,''), COALESCE(NEW.assistant_message,''),
                COALESCE(NEW.events_json,'[]'), NEW.duration_ms, NEW.created_at, NEW.archived_at);
    ELSIF TG_OP = 'INSERT' THEN
        INSERT INTO transcript_bodies
            (id, turn_id, session_key, channel_id, agent_id, provider, dispatch_id, user_message,
             assistant_message, events_json, duration_ms, created_at, channel_context, record_ids)
        VALUES (NEW.id, NEW.turn_id, NEW.session_key, NEW.channel_id, NEW.agent_id, NEW.provider,
                NEW.dispatch_id, COALESCE(NEW.user_message,''), COALESCE(NEW.assistant_message,''),
                COALESCE(NEW.events_json,'[]'), NEW.duration_ms, NEW.created_at, NEW.channel_context, NEW.record_ids);
    ELSE
        UPDATE transcript_bodies SET
            session_key = CASE WHEN OLD.session_key IS DISTINCT FROM NEW.session_key THEN NEW.session_key ELSE session_key END,
            channel_id = CASE WHEN OLD.channel_id IS DISTINCT FROM NEW.channel_id THEN NEW.channel_id ELSE channel_id END,
            agent_id = CASE WHEN OLD.agent_id IS DISTINCT FROM NEW.agent_id THEN NEW.agent_id ELSE agent_id END,
            provider = CASE WHEN OLD.provider IS DISTINCT FROM NEW.provider THEN NEW.provider ELSE provider END,
            duration_ms = CASE WHEN OLD.duration_ms IS DISTINCT FROM NEW.duration_ms THEN NEW.duration_ms ELSE duration_ms END,
            dispatch_id = NEW.dispatch_id, user_message = NEW.user_message, assistant_message = NEW.assistant_message,
            events_json = NEW.events_json, created_at = NEW.created_at,
            channel_context = NEW.channel_context, record_ids = NEW.record_ids
        WHERE id = OLD.id;
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER adk_archive_transcript INSTEAD OF INSERT OR DELETE ON session_transcripts_archive
FOR EACH ROW EXECUTE FUNCTION adk_store_transcript();
CREATE TRIGGER adk_store_transcript INSTEAD OF INSERT OR UPDATE ON session_transcripts
FOR EACH ROW EXECUTE FUNCTION adk_store_transcript();

CREATE OR REPLACE FUNCTION adk_notify_stored_turn() RETURNS TRIGGER LANGUAGE plpgsql AS $$
BEGIN
    PERFORM adk_notify_dashboard('turn', NEW.turn_id, NULL, 'updated', NULL,
        jsonb_build_object('agent_id', agent_id, 'channel_id', channel_id, 'running', FALSE))
    FROM session_transcripts WHERE id = NEW.id;
    RETURN NULL;
END;
$$;
