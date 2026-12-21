CREATE FUNCTION adk_notify_intake_route_release() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE wake_key TEXT;
BEGIN
    wake_key := json_build_object('route', NEW.channel_id)::TEXT;
    PERFORM pg_notify('adk_cluster_intake',
        CASE WHEN octet_length(wake_key) <= 512 THEN wake_key ELSE '' END);
    RETURN NULL;
END;
$$;

CREATE TRIGGER adk_intake_route_release_wakeup
AFTER UPDATE OF status, routing_state, replay_disposition ON intake_outbox
FOR EACH ROW WHEN (
    (OLD.status IS DISTINCT FROM NEW.status
     AND NEW.status IN ('done', 'unknown', 'failed_pre_accept', 'failed_post_accept'))
    OR OLD.replay_disposition IS DISTINCT FROM NEW.replay_disposition
    OR (OLD.routing_state = 'held' AND NEW.routing_state IS DISTINCT FROM 'held')
)
EXECUTE FUNCTION adk_notify_intake_route_release();
