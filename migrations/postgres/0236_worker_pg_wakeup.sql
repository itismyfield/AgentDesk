CREATE FUNCTION adk_notify_outbox() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'UPDATE' THEN
        IF ROW(OLD.status, OLD.next_attempt_at)
            IS NOT DISTINCT FROM ROW(NEW.status, NEW.next_attempt_at) THEN
            RETURN NULL;
        END IF;
    END IF;
    PERFORM pg_notify('adk_outbox', '');
    RETURN NULL;
END;
$$;

CREATE TRIGGER adk_outbox_wakeup
AFTER INSERT OR UPDATE OF status, next_attempt_at ON message_outbox
FOR EACH ROW WHEN (NEW.status = 'pending')
EXECUTE FUNCTION adk_notify_outbox();

CREATE FUNCTION adk_notify_cluster_intake() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE wake_key TEXT;
BEGIN
    IF TG_OP = 'UPDATE' THEN
        IF ROW(OLD.target_instance_id, OLD.provider, OLD.owner_instance_id, OLD.owner_generation,
               OLD.admission_kind, OLD.routing_state, OLD.routing_receipt_id, OLD.home_epoch,
               OLD.replay_source_message_ids)
            IS NOT DISTINCT FROM
           ROW(NEW.target_instance_id, NEW.provider, NEW.owner_instance_id, NEW.owner_generation,
               NEW.admission_kind, NEW.routing_state, NEW.routing_receipt_id, NEW.home_epoch,
               NEW.replay_source_message_ids)
           AND OLD.status IN ('pending', 'claimed') THEN
            RETURN NULL;
        END IF;
    END IF;
    wake_key := json_build_array(NEW.target_instance_id, NEW.provider)::TEXT;
    PERFORM pg_notify('adk_cluster_intake',
        CASE WHEN octet_length(wake_key) <= 512 THEN wake_key ELSE '' END);
    RETURN NULL;
END;
$$;

CREATE TRIGGER adk_cluster_intake_wakeup
AFTER INSERT OR UPDATE OF status, target_instance_id, provider, owner_instance_id, owner_generation,
    admission_kind, routing_state, routing_receipt_id, home_epoch, replay_source_message_ids ON intake_outbox
FOR EACH ROW WHEN (NEW.status = 'pending' AND NEW.home_epoch IS NULL)
EXECUTE FUNCTION adk_notify_cluster_intake();

CREATE FUNCTION adk_notify_routine_due() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'UPDATE' THEN
        IF ROW(OLD.status, OLD.schedule, OLD.next_due_at, OLD.in_flight_run_id, OLD.pause_reason)
            IS NOT DISTINCT FROM
           ROW(NEW.status, NEW.schedule, NEW.next_due_at, NEW.in_flight_run_id, NEW.pause_reason)
           AND (NEW.status <> 'paused' OR OLD.updated_at IS NOT DISTINCT FROM NEW.updated_at) THEN
            RETURN NULL;
        END IF;
    END IF;
    PERFORM pg_notify('adk_routine_due', '');
    RETURN NULL;
END;
$$;

CREATE TRIGGER adk_routine_due_wakeup
AFTER INSERT OR UPDATE OF status, schedule, next_due_at, in_flight_run_id, pause_reason, updated_at ON routines
FOR EACH ROW WHEN (NEW.status = 'paused' OR
    (NEW.status = 'enabled' AND NEW.in_flight_run_id IS NULL AND
        (NEW.next_due_at IS NOT NULL OR NEW.schedule IS NOT NULL)))
EXECUTE FUNCTION adk_notify_routine_due();

CREATE FUNCTION adk_notify_routine_run() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'UPDATE' THEN
        IF ROW(OLD.status, OLD.action, OLD.turn_id, OLD.next_retry_at, OLD.result_json->>'owner_recovering')
            IS NOT DISTINCT FROM
           ROW(NEW.status, NEW.action, NEW.turn_id, NEW.next_retry_at, NEW.result_json->>'owner_recovering') THEN
            RETURN NULL;
        END IF;
    END IF;
    PERFORM pg_notify('adk_routine_due', '');
    RETURN NULL;
END;
$$;

CREATE TRIGGER adk_routine_run_wakeup
AFTER INSERT OR UPDATE OF status, action, turn_id, next_retry_at, result_json ON routine_runs
FOR EACH ROW WHEN (NEW.status = 'running')
EXECUTE FUNCTION adk_notify_routine_run();
