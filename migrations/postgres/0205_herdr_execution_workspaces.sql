-- One record per Herdr execution nonce. A sessions row holds only its current execution; this
-- table keeps each execution's owner, pane and evidence after a successor replaces it or the row
-- is deleted, so a workspace whose marker was replaced by a display name can still be found.
CREATE TABLE IF NOT EXISTS herdr_execution_workspaces (
    execution_nonce TEXT PRIMARY KEY,
    owner JSONB NOT NULL,
    state TEXT NOT NULL,
    location JSONB,
    expected JSONB,
    successor_nonce TEXT,
    workspace_id TEXT,
    witness JSONB,
    display_name TEXT,
    display_state TEXT NOT NULL DEFAULT 'none'
        CHECK (display_state IN ('none', 'requested', 'shown', 'kept', 'cancelled')),
    removal TEXT NOT NULL DEFAULT 'untried',
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS herdr_execution_workspaces_display_due
    ON herdr_execution_workspaces (execution_nonce)
    WHERE display_state = 'requested';

-- Upserts `payload`'s execution; pane and evidence are filled once and never cleared. An asked-for
-- display ends once the execution is retired, replaced or its row deleted (`gone`).
CREATE OR REPLACE FUNCTION agentdesk_keep_herdr_execution(
    payload JSONB,
    successor TEXT,
    gone BOOLEAN
) RETURNS VOID
LANGUAGE plpgsql
AS $$
DECLARE
    nonce TEXT := payload ->> 'execution_nonce';
    ended BOOLEAN := gone OR successor IS NOT NULL OR payload ->> 'state' = 'retired';
BEGIN
    IF jsonb_typeof(payload) IS DISTINCT FROM 'object'
        OR COALESCE(nonce, '') = ''
        OR jsonb_typeof(payload -> 'owner') IS DISTINCT FROM 'object' THEN
        RETURN;
    END IF;
    INSERT INTO herdr_execution_workspaces AS kept
        (execution_nonce, owner, state, location, expected, successor_nonce)
    VALUES (
        nonce,
        payload -> 'owner',
        COALESCE(payload ->> 'state', 'unknown'),
        NULLIF(payload -> 'location', 'null'::jsonb),
        NULLIF(payload -> 'expected', 'null'::jsonb),
        successor
    )
    ON CONFLICT (execution_nonce) DO UPDATE SET
        state = EXCLUDED.state,
        location = COALESCE(kept.location, EXCLUDED.location),
        expected = COALESCE(kept.expected, EXCLUDED.expected),
        successor_nonce = COALESCE(kept.successor_nonce, EXCLUDED.successor_nonce),
        display_state = CASE
            WHEN ended AND kept.display_state = 'requested' THEN 'cancelled'
            ELSE kept.display_state
        END,
        updated_at = NOW()
    WHERE kept.owner = EXCLUDED.owner;
END
$$;

-- Runs in the statement that writes the row, so an old writer keeps the record too.
CREATE OR REPLACE FUNCTION agentdesk_keep_herdr_executions()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    IF TG_OP <> 'INSERT' AND OLD.hosted_execution IS NOT NULL THEN
        PERFORM agentdesk_keep_herdr_execution(
            OLD.hosted_execution,
            CASE WHEN TG_OP = 'UPDATE' THEN NULLIF(
                NEW.hosted_execution ->> 'execution_nonce',
                OLD.hosted_execution ->> 'execution_nonce'
            ) END,
            TG_OP = 'DELETE' OR NEW.hosted_execution IS NULL
        );
    END IF;
    IF TG_OP <> 'DELETE' AND NEW.hosted_execution IS NOT NULL THEN
        PERFORM agentdesk_keep_herdr_execution(NEW.hosted_execution, NULL, FALSE);
    END IF;
    RETURN NULL;
END
$$;

DROP TRIGGER IF EXISTS keep_herdr_executions ON sessions;
CREATE TRIGGER keep_herdr_executions
    AFTER INSERT OR DELETE OR UPDATE OF hosted_execution ON sessions
    FOR EACH ROW EXECUTE FUNCTION agentdesk_keep_herdr_executions();

SELECT agentdesk_keep_herdr_execution(hosted_execution, NULL, FALSE)
FROM sessions
WHERE hosted_execution IS NOT NULL;
