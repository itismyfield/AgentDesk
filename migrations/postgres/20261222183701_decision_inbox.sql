CREATE TABLE dashboard_users (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    color TEXT NOT NULL CHECK (color ~ '^#[0-9A-Fa-f]{6}$'),
    role TEXT NOT NULL CHECK (role IN ('owner', 'member')),
    discord_user_id TEXT UNIQUE,
    revision BIGINT NOT NULL DEFAULT 1,
    CHECK (role = 'owner' OR discord_user_id IS NOT NULL)
);
CREATE UNIQUE INDEX idx_dashboard_users_owner ON dashboard_users (role) WHERE role = 'owner';
INSERT INTO dashboard_users (id, name, color, role) VALUES ('u_owner', '소유자', '#6E56CF', 'owner');

CREATE TABLE user_session_pairings (
    pairing_id UUID PRIMARY KEY,
    binding_hash TEXT NOT NULL UNIQUE,
    button_hash TEXT UNIQUE,
    display_code SMALLINT NOT NULL CHECK (display_code BETWEEN 10 AND 99),
    browser TEXT NOT NULL,
    user_id TEXT NOT NULL REFERENCES dashboard_users (id),
    discord_user_id TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending'
        CHECK (state IN ('pending', 'approved', 'rejected', 'expired', 'consumed')),
    dm_state TEXT NOT NULL DEFAULT 'pending' CHECK (dm_state IN ('pending', 'sent', 'failed')),
    dm_claimed_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    decided_at TIMESTAMPTZ,
    expires_at TIMESTAMPTZ NOT NULL
);
CREATE UNIQUE INDEX idx_user_session_pairings_code ON user_session_pairings (display_code)
    WHERE state = 'pending';

CREATE TABLE user_sessions (
    token_hash TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES dashboard_users (id),
    discord_user_id TEXT NOT NULL,
    secure BOOLEAN NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    renewed_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at TIMESTAMPTZ NOT NULL,
    revoked_at TIMESTAMPTZ
);

ALTER TABLE decision_input_events
    ADD COLUMN source TEXT NOT NULL DEFAULT 'discord' CHECK (source IN ('discord', 'dashboard'));

CREATE INDEX idx_decision_requests_newest ON decision_requests (created_at DESC, request_id DESC);

CREATE FUNCTION adk_notify_dashboard(
    topic TEXT, id TEXT, project_id TEXT, op TEXT, revision BIGINT, hint JSONB
) RETURNS VOID LANGUAGE sql AS $$
    SELECT pg_notify('adk_dashboard', jsonb_build_object(
        'topic', topic, 'id', id, 'project_id', project_id,
        'op', op, 'revision', revision, 'hint', hint)::TEXT);
$$;

CREATE FUNCTION adk_notify_decision() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE changed UUID;
BEGIN
    IF TG_TABLE_NAME = 'decision_delivery_attempts' THEN
        SELECT e.request_id INTO changed FROM decision_input_events e WHERE e.event_id = NEW.event_id;
    ELSE
        changed := NEW.request_id;
    END IF;
    IF changed IS NOT NULL THEN
        PERFORM adk_notify_dashboard('decision', changed::TEXT, NULL,
            CASE WHEN TG_TABLE_NAME = 'decision_requests' AND TG_OP = 'INSERT'
                 THEN 'created' ELSE 'updated' END, NULL, NULL);
    END IF;
    RETURN NULL;
END;
$$;

CREATE TRIGGER adk_decision_created AFTER INSERT ON decision_requests
FOR EACH ROW EXECUTE FUNCTION adk_notify_decision();

CREATE TRIGGER adk_decision_closed AFTER UPDATE OF closed_at ON decision_requests
FOR EACH ROW WHEN (OLD.closed_at IS DISTINCT FROM NEW.closed_at)
EXECUTE FUNCTION adk_notify_decision();

CREATE TRIGGER adk_decision_input AFTER INSERT ON decision_input_events
FOR EACH ROW EXECUTE FUNCTION adk_notify_decision();

CREATE TRIGGER adk_decision_posting AFTER INSERT ON decision_publications
FOR EACH ROW EXECUTE FUNCTION adk_notify_decision();

CREATE TRIGGER adk_decision_published AFTER UPDATE OF state ON decision_publications
FOR EACH ROW WHEN (OLD.state IS DISTINCT FROM NEW.state)
EXECUTE FUNCTION adk_notify_decision();

CREATE TRIGGER adk_decision_delivery AFTER UPDATE OF state ON decision_delivery_attempts
FOR EACH ROW WHEN (OLD.state IS DISTINCT FROM NEW.state)
EXECUTE FUNCTION adk_notify_decision();
