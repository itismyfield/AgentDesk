CREATE OR REPLACE FUNCTION adk_notify_agent_working() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    before_id TEXT;
    after_id TEXT;
    key TEXT;
BEGIN
    IF TG_OP <> 'INSERT' THEN
        key := OLD.session_key;
        IF OLD.closed_at IS NULL AND OLD.status IN ('turn_active', 'awaiting_bg') THEN
            before_id := OLD.agent_id;
        END IF;
    END IF;
    IF TG_OP <> 'DELETE' THEN
        key := NEW.session_key;
        IF NEW.closed_at IS NULL AND NEW.status IN ('turn_active', 'awaiting_bg') THEN
            after_id := NEW.agent_id;
        END IF;
    END IF;
    IF before_id IS DISTINCT FROM after_id THEN
        PERFORM adk_notify_dashboard('agent', a.id, NULL, 'updated', NULL,
            jsonb_build_object('working', EXISTS (
                SELECT 1 FROM sessions s WHERE s.agent_id = a.id AND s.closed_at IS NULL
                  AND s.status IN ('turn_active', 'awaiting_bg')
                  AND s.last_heartbeat > NOW() - INTERVAL '5 minutes'),
                'session', jsonb_build_object('key', key, 'active', a.id IS NOT DISTINCT FROM after_id)))
        FROM unnest(ARRAY[before_id, after_id]) AS a(id) WHERE a.id IS NOT NULL;
    END IF;
    RETURN NULL;
END;
$$;
