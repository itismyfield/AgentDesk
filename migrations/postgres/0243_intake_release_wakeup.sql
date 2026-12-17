CREATE FUNCTION adk_notify_intake_release() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE wake_key TEXT := json_build_array(OLD.channel_id, '')::TEXT;
BEGIN
    PERFORM pg_notify('adk_cluster_intake',
        CASE WHEN octet_length(wake_key) <= 512 THEN wake_key ELSE '' END);
    RETURN NULL;
END;
$$;

CREATE TRIGGER adk_intake_release_wakeup
AFTER UPDATE OF status, routing_state ON intake_outbox FOR EACH ROW
WHEN ((OLD.routing_state='held' AND NEW.routing_state IS DISTINCT FROM 'held')
      OR OLD.status IN ('pending','claimed','accepted','spawned','dispatched')
      AND (NEW.status IN ('done','failed_pre_accept','failed_post_accept','unknown')
           OR (OLD.status = 'claimed' AND NEW.status = 'pending')))
EXECUTE FUNCTION adk_notify_intake_release();
