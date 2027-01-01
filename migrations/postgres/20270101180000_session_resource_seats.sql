ALTER TABLE sessions ADD COLUMN resource_seat JSONB;

CREATE INDEX sessions_resource_seat_idx ON sessions ((resource_seat->>'resource'))
    WHERE resource_seat IS NOT NULL;

CREATE FUNCTION sessions_keep_resource_seat() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    working TEXT[] := '{turn_active,working,awaiting_bg}';
BEGIN
    IF NEW.closed_at IS NOT NULL OR NEW.hosted_execution->>'state' = 'retired'
       OR NEW.hosted_execution->>'execution_nonce' IS DISTINCT FROM OLD.hosted_execution->>'execution_nonce' THEN
        NEW.resource_seat := NULL;
    ELSIF NEW.status = ANY(working) THEN
        NEW.resource_seat := NEW.resource_seat - 'rested_at';
    ELSIF OLD.status = ANY(working) THEN
        NEW.resource_seat := NEW.resource_seat || jsonb_build_object('rested_at', clock_timestamp());
    END IF;
    IF NEW.resource_seat IS NULL THEN
        PERFORM pg_notify('adk_project_engine', '');
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER trg_sessions_resource_seat
    BEFORE UPDATE ON sessions
    FOR EACH ROW WHEN (OLD.resource_seat IS NOT NULL)
    EXECUTE FUNCTION sessions_keep_resource_seat();
