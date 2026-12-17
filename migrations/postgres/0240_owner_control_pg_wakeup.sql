CREATE FUNCTION adk_notify_owner_control() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_TABLE_NAME = 'intake_outbox' THEN
        IF OLD.replay_preserved #> '{projection,binding}' IS NOT DISTINCT FROM
           NEW.replay_preserved #> '{projection,binding}' AND (
            (OLD.routing_receipt_id IS NULL AND NEW.routing_receipt_id IS NULL)
            OR ROW(OLD.id, OLD.provider, OLD.channel_id, OLD.owner_instance_id, OLD.owner_generation,
                   OLD.routing_receipt_id, OLD.routing_plan #>> '{home_proof,o_home}' IS NOT NULL)
               IS NOT DISTINCT FROM
               ROW(NEW.id, NEW.provider, NEW.channel_id, NEW.owner_instance_id, NEW.owner_generation,
                   NEW.routing_receipt_id, NEW.routing_plan #>> '{home_proof,o_home}' IS NOT NULL)
        ) AND (
            (OLD.routing_state IS DISTINCT FROM 'held' AND NEW.routing_state IS DISTINCT FROM 'held')
            OR ROW(OLD.routing_state, OLD.target_instance_id, OLD.routing_wait_owner_generation,
                   OLD.routing_home_revision, OLD.routing_not_before, OLD.routing_plan)
               IS NOT DISTINCT FROM
               ROW(NEW.routing_state, NEW.target_instance_id, NEW.routing_wait_owner_generation,
                   NEW.routing_home_revision, NEW.routing_not_before, NEW.routing_plan)
        ) THEN
            RETURN NULL;
        END IF;
    ELSIF ROW(OLD.id, OLD.provider, OLD.raw_channel_id, OLD.owner_instance_id, OLD.generation,
              OLD.status, OLD.routing_adoption, OLD.routing_cleanup, OLD.routing_cleanup_state,
              OLD.routing_cleanup_deadline, OLD.routing_cleanup_seen, OLD.routing_cleanup_next,
              OLD.routing_cleanup_attempts, OLD.routing_cleanup_claim, OLD.routing_cleanup_deferred)
          IS NOT DISTINCT FROM
          ROW(NEW.id, NEW.provider, NEW.raw_channel_id, NEW.owner_instance_id, NEW.generation,
              NEW.status, NEW.routing_adoption, NEW.routing_cleanup, NEW.routing_cleanup_state,
              NEW.routing_cleanup_deadline, NEW.routing_cleanup_seen, NEW.routing_cleanup_next,
              NEW.routing_cleanup_attempts, NEW.routing_cleanup_claim, NEW.routing_cleanup_deferred) THEN
        RETURN NULL;
    END IF;
    PERFORM pg_notify('adk_owner_control', '');
    RETURN NULL;
END;
$$;

CREATE TRIGGER adk_owner_control_wakeup
AFTER INSERT OR DELETE OR UPDATE OF id, provider, raw_channel_id, owner_instance_id, generation, status,
    routing_adoption, routing_cleanup, routing_cleanup_state, routing_cleanup_deadline, routing_cleanup_seen,
    routing_cleanup_next, routing_cleanup_attempts, routing_cleanup_claim, routing_cleanup_deferred ON intake_session_owners
FOR EACH ROW EXECUTE FUNCTION adk_notify_owner_control();

CREATE TRIGGER adk_owner_intake_wakeup
AFTER INSERT OR DELETE OR UPDATE OF id, provider, channel_id, owner_instance_id, owner_generation,
    routing_receipt_id, routing_state, target_instance_id, routing_wait_owner_generation, routing_home_revision,
    routing_not_before, routing_plan, replay_preserved ON intake_outbox
FOR EACH ROW EXECUTE FUNCTION adk_notify_owner_control();
