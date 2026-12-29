LOCK TABLE sessions, session_key_aliases IN SHARE ROW EXCLUSIVE MODE;

DO $$
BEGIN
    IF EXISTS (SELECT FROM sessions JOIN session_key_aliases USING (session_key)) THEN
        RAISE EXCEPTION USING ERRCODE = '23505', CONSTRAINT = 'session_locator_namespace',
            MESSAGE = 'session locator has competing owners';
    END IF;
END;
$$;

CREATE OR REPLACE FUNCTION agentdesk_lock_session_locator(locator TEXT)
RETURNS void LANGUAGE SQL STRICT AS $$
    SELECT pg_advisory_xact_lock(4913, hashtext('locator:' || locator));
$$;

CREATE OR REPLACE FUNCTION agentdesk_guard_session_locator_namespace()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.session_key IS NULL OR (TG_OP = 'UPDATE' AND OLD.session_key = NEW.session_key) THEN
        RETURN NEW;
    END IF;
    IF current_setting('transaction_isolation') NOT IN ('read committed', 'read uncommitted') THEN
        RAISE EXCEPTION USING ERRCODE = '40001', MESSAGE = 'locator registration needs a fresh statement snapshot';
    END IF;
    PERFORM agentdesk_lock_session_locator(NEW.session_key);
    IF (CASE WHEN TG_TABLE_NAME = 'sessions'
        THEN EXISTS (SELECT FROM session_key_aliases WHERE session_key = NEW.session_key)
        ELSE EXISTS (SELECT FROM sessions WHERE session_key = NEW.session_key)
    END) THEN
        RAISE EXCEPTION USING ERRCODE = '23505', CONSTRAINT = 'session_locator_namespace',
            MESSAGE = 'session locator already belongs to the other namespace';
    END IF;
    RETURN NEW;
END;
$$;

DROP TRIGGER trg_sessions_locator_namespace_release ON sessions;
DROP TRIGGER trg_session_key_aliases_locator_namespace_release ON session_key_aliases;
DROP FUNCTION agentdesk_release_session_locator_namespace();
DROP TABLE session_locator_namespace;
