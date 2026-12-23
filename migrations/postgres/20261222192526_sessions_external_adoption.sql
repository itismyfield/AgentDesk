ALTER TABLE sessions ADD COLUMN external_source_key TEXT;

ALTER TABLE sessions ADD CONSTRAINT sessions_external_source_requires_bound CHECK (
    external_source_key IS NULL
    OR (
        BTRIM(external_source_key) <> ''
        AND NULLIF(BTRIM(claude_session_id), '') IS NOT NULL
        AND COALESCE(jsonb_typeof(hosted_execution -> 'ownership' -> 'external_owned') = 'object', FALSE)
        AND COALESCE(hosted_execution ->> 'state' = 'bound', FALSE)
    )
) NOT VALID;

CREATE UNIQUE INDEX sessions_external_source_uidx
    ON sessions (external_source_key)
    WHERE external_source_key IS NOT NULL;

CREATE UNIQUE INDEX sessions_external_provider_session_uidx
    ON sessions (LOWER(BTRIM(provider)), LOWER(BTRIM(claude_session_id)))
    WHERE external_source_key IS NOT NULL;

CREATE OR REPLACE FUNCTION agentdesk_hosted_execution_deletable(payload JSONB)
RETURNS BOOLEAN
LANGUAGE SQL
IMMUTABLE
AS $$
    SELECT payload IS NULL
        OR COALESCE(
            jsonb_typeof(payload) = 'object'
                AND payload -> 'schema' = '1'::jsonb
                AND payload ->> 'state' = 'retired'
                AND payload -> 'ownership' IS NULL,
            FALSE
        )
$$;

CREATE FUNCTION sessions_external_delete_fence() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'external_owned_fence: session % keeps its external adoption record', OLD.id
        USING CONSTRAINT = 'external_owned_fence';
END
$$;

CREATE TRIGGER trg_sessions_external_delete_fence
    BEFORE DELETE ON sessions FOR EACH ROW
    WHEN (OLD.hosted_execution -> 'ownership' IS NOT NULL)
    EXECUTE FUNCTION sessions_external_delete_fence();

CREATE TABLE external_threads (
    thread_id TEXT PRIMARY KEY
);

CREATE FUNCTION sessions_external_thread_record() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO external_threads (thread_id) VALUES (NEW.channel_id) ON CONFLICT DO NOTHING;
    RETURN NULL;
END
$$;

CREATE TRIGGER trg_sessions_external_thread_record
    AFTER INSERT OR UPDATE OF hosted_execution, channel_id ON sessions FOR EACH ROW
    WHEN (NEW.hosted_execution -> 'ownership' IS NOT NULL AND NEW.channel_id IS NOT NULL)
    EXECUTE FUNCTION sessions_external_thread_record();
