ALTER TABLE sessions ADD COLUMN last_closed_turn_nonce TEXT;

CREATE FUNCTION sessions_close_turn() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.hosted_execution->'ownership' IS NOT NULL THEN
        RETURN NEW;
    END IF;
    IF NEW.status = 'turn_active' AND OLD.status IS DISTINCT FROM 'turn_active'
       AND NEW.hosted_execution->>'state' = 'retired'
       AND NEW.active_turn_nonce = OLD.last_closed_turn_nonce THEN
        RETURN NULL;
    END IF;
    IF NEW.active_turn_nonce IS NOT NULL
       AND (NEW.hosted_execution IS NULL AND NEW.status = 'disconnected'
         OR NEW.hosted_execution->>'state' = 'retired' AND NEW.status IN ('idle', 'disconnected')) THEN
        NEW.last_closed_turn_nonce := NEW.active_turn_nonce;
        NEW.active_turn_nonce := NULL;
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER trg_sessions_close_turn
    BEFORE UPDATE OF status, active_turn_nonce ON sessions
    FOR EACH ROW EXECUTE FUNCTION sessions_close_turn();

UPDATE sessions SET status = status
 WHERE active_turn_nonce IS NOT NULL
   AND hosted_execution->'ownership' IS NULL
   AND NOT replay_session_held(current_replay_receipt_id, active_dispatch_id)
   AND (hosted_execution->>'state' = 'retired' AND status IN ('idle', 'disconnected')
     OR hosted_execution IS NULL AND status = 'disconnected'
        AND COALESCE(last_heartbeat, created_at) < NOW() - INTERVAL '1 hour');
