CREATE FUNCTION adk_queue_release_changed() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    unchanged BOOLEAN := FALSE;
    old_channel TEXT;
    new_channel TEXT;
BEGIN
    IF TG_OP = 'UPDATE' THEN
        CASE TG_TABLE_NAME
            WHEN 'intake_outbox' THEN unchanged := ROW(OLD.status, OLD.routing_state, OLD.replay_preserved,
                OLD.routing_receipt_id, OLD.owner_instance_id, OLD.owner_generation)
                IS NOT DISTINCT FROM ROW(NEW.status, NEW.routing_state, NEW.replay_preserved,
                NEW.routing_receipt_id, NEW.owner_instance_id, NEW.owner_generation);
            WHEN 'sessions' THEN unchanged := ROW(OLD.channel_id, OLD.thread_channel_id, OLD.provider, OLD.instance_id,
                OLD.discord_token_hash, OLD.closed_at, OLD.hosted_execution,
                COALESCE(LOWER(BTRIM(OLD.status)), '') IN ('disconnected', 'aborted'))
                IS NOT DISTINCT FROM ROW(NEW.channel_id, NEW.thread_channel_id, NEW.provider, NEW.instance_id,
                NEW.discord_token_hash, NEW.closed_at, NEW.hosted_execution,
                COALESCE(LOWER(BTRIM(NEW.status)), '') IN ('disconnected', 'aborted'));
            WHEN 'intake_session_owners' THEN unchanged := ROW(OLD.provider, OLD.raw_channel_id,
                OLD.owner_instance_id, OLD.generation, OLD.status, OLD.routing_cleanup)
                IS NOT DISTINCT FROM ROW(NEW.provider, NEW.raw_channel_id,
                NEW.owner_instance_id, NEW.generation, NEW.status, NEW.routing_cleanup);
            ELSE unchanged := ROW(OLD.status, OLD.labels, OLD.capabilities->'intake_worker')
                IS NOT DISTINCT FROM ROW(NEW.status, NEW.labels, NEW.capabilities->'intake_worker')
                AND NEW.last_heartbeat_at - OLD.last_heartbeat_at <= make_interval(secs => 2 * COALESCE(
                    jsonb_path_query_first(NEW.capabilities, '$.cluster_heartbeat_interval_secs ? (@.type() == "number")')::DOUBLE PRECISION, 10));
        END CASE;
    END IF;
    IF unchanged THEN RETURN NULL; END IF;
    CASE TG_TABLE_NAME
        WHEN 'worker_nodes' THEN new_channel := '';
        WHEN 'intake_session_owners' THEN old_channel := OLD.raw_channel_id; new_channel := NEW.raw_channel_id;
        ELSE old_channel := OLD.channel_id; new_channel := NEW.channel_id;
    END CASE;
    PERFORM pg_notify('adk_cluster_intake', json_build_array('queue-release', channel)::TEXT)
    FROM (SELECT old_channel AS channel UNION SELECT new_channel) released WHERE channel IS NOT NULL;
    RETURN NULL;
END;
$$;

CREATE TRIGGER adk_queue_release_outbox
AFTER INSERT OR DELETE OR UPDATE OF status, routing_state, replay_preserved, routing_receipt_id,
    owner_instance_id, owner_generation ON intake_outbox
FOR EACH ROW EXECUTE FUNCTION adk_queue_release_changed();

CREATE TRIGGER adk_queue_release_sessions
AFTER INSERT OR DELETE OR UPDATE OF channel_id, thread_channel_id, provider, instance_id, discord_token_hash,
    closed_at, hosted_execution, status ON sessions
FOR EACH ROW EXECUTE FUNCTION adk_queue_release_changed();

CREATE TRIGGER adk_queue_release_owners
AFTER INSERT OR DELETE OR UPDATE OF provider, raw_channel_id, owner_instance_id, generation, status,
    routing_cleanup ON intake_session_owners
FOR EACH ROW EXECUTE FUNCTION adk_queue_release_changed();

CREATE TRIGGER adk_queue_release_worker
AFTER INSERT OR DELETE OR UPDATE OF status, labels, capabilities, last_heartbeat_at ON worker_nodes
FOR EACH ROW EXECUTE FUNCTION adk_queue_release_changed();
