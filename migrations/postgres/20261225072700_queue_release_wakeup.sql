CREATE FUNCTION adk_worker_intake_eligibility(node worker_nodes) RETURNS JSONB LANGUAGE sql STABLE AS $$
    SELECT jsonb_build_object(
        'channel', '',
        'status', node.status,
        'labels', node.labels,
        'worker', node.capabilities->'intake_worker',
        'heartbeat', node.last_heartbeat_at >= NOW() - make_interval(secs => COALESCE(jsonb_path_query_first(
            node.capabilities, '$.cluster_lease_ttl_secs ? (@.type() == "number")')::DOUBLE PRECISION, 30)),
        'evidence', jsonb_path_query_first(node.capabilities, '$.execution_readiness ? (@.expires_at_ms > $now
            && @.observed_at_ms <= $now + 5000 && @.expires_at_ms - @.observed_at_ms <= 120000)',
            clock.at, TRUE) - '{observed_at_ms,expires_at_ms,disk_free_bytes}'::TEXT[],
        'pollers', jsonb_path_query_array(node.capabilities,
            '$.intake_poller.keyvalue() ? (@.value >= $now - $ttl).key', clock.at, TRUE))
    FROM (SELECT jsonb_build_object('now', (EXTRACT(EPOCH FROM NOW()) * 1000)::BIGINT,
        'ttl', CASE WHEN node.capabilities->'intake_poller_pg_wakeup' = 'true'::JSONB
            THEN 90000 ELSE 30000 END) AS at) clock
$$;

CREATE FUNCTION adk_queue_release_changed() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    old_state JSONB := to_jsonb(OLD);
    new_state JSONB := to_jsonb(NEW);
    ended TEXT[] := '{disconnected,aborted}';
BEGIN
    IF TG_TABLE_NAME = 'worker_nodes' THEN
        old_state := adk_worker_intake_eligibility(OLD);
        new_state := adk_worker_intake_eligibility(NEW);
    ELSIF TG_TABLE_NAME = 'sessions' THEN
        old_state := old_state || jsonb_build_object('status', COALESCE(LOWER(BTRIM(OLD.status)), '') = ANY(ended));
        new_state := new_state || jsonb_build_object('status', COALESCE(LOWER(BTRIM(NEW.status)), '') = ANY(ended));
    END IF;
    IF TG_OP = 'UPDATE' AND NOT EXISTS (SELECT FROM unnest(TG_ARGV) AS field
        WHERE old_state->field IS DISTINCT FROM new_state->field) THEN
        RETURN NULL;
    END IF;
    PERFORM pg_notify('adk_cluster_intake', json_build_array('queue-release', channel)::TEXT)
    FROM (SELECT old_state->>TG_ARGV[0] AS channel UNION SELECT new_state->>TG_ARGV[0]) released
    WHERE channel IS NOT NULL;
    RETURN NULL;
END;
$$;

CREATE TRIGGER adk_queue_release_outbox AFTER INSERT OR DELETE OR UPDATE ON intake_outbox
FOR EACH ROW EXECUTE FUNCTION adk_queue_release_changed('channel_id', 'status', 'routing_state',
    'replay_preserved', 'routing_receipt_id', 'owner_instance_id', 'owner_generation');

CREATE TRIGGER adk_queue_release_sessions
AFTER INSERT OR DELETE OR UPDATE OF channel_id, thread_channel_id, provider, instance_id, discord_token_hash,
    closed_at, hosted_execution, status ON sessions
FOR EACH ROW EXECUTE FUNCTION adk_queue_release_changed('channel_id', 'thread_channel_id', 'provider',
    'instance_id', 'discord_token_hash', 'closed_at', 'hosted_execution', 'status');

CREATE TRIGGER adk_queue_release_owners AFTER INSERT OR DELETE OR UPDATE ON intake_session_owners
FOR EACH ROW EXECUTE FUNCTION adk_queue_release_changed('raw_channel_id', 'provider', 'owner_instance_id',
    'generation', 'status', 'routing_cleanup');

CREATE TRIGGER adk_queue_release_worker
AFTER INSERT OR DELETE OR UPDATE OF status, labels, capabilities, last_heartbeat_at ON worker_nodes
FOR EACH ROW EXECUTE FUNCTION adk_queue_release_changed('channel', 'status', 'labels', 'worker', 'heartbeat',
    'evidence', 'pollers');
