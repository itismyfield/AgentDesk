CREATE OR REPLACE FUNCTION release_project_thread_owner() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    o intake_session_owners;
    detached boolean := TG_OP = 'DELETE' OR
        (OLD.node_id, OLD.executor, OLD.evidence->>'parent', OLD.evidence->>'thread_id')
        IS DISTINCT FROM
        (NEW.node_id, NEW.executor, NEW.evidence->>'parent', NEW.evidence->>'thread_id');
BEGIN
    IF detached OR NEW.state IN ('reserved', 'unknown')
       OR NEW.outcome IN ('cancelled', 'not_started', 'stopped')
       OR (NEW.outcome IN ('errored', 'superseded') AND NEW.evidence->>'turn_id' IS NULL)
       OR NEW.evidence->'cancel' = 'true'::jsonb OR NEW.evidence->'released' = 'true'::jsonb
    THEN
        SELECT * INTO o FROM intake_session_owners
        WHERE status = 'active' AND (project_run_id = OLD.id OR project_handoff_id = OLD.id
            AND (detached OR NEW.evidence->'cancel' = 'true' AND OLD.evidence->'cancel' IS DISTINCT FROM 'true'))
        FOR UPDATE;
        IF NOT FOUND THEN RETURN NULL; END IF;
        IF project_thread_has_input(o) THEN
            UPDATE intake_outbox SET routing_state = 'held', status = 'unknown',
                claimed_at = NULL, claim_owner = NULL, accepted_at = NULL, spawned_at = NULL,
                completed_at = NULL, owner_instance_id = NULL, owner_generation = NULL,
                routing_wait_owner_generation = o.generation
            WHERE id IN (
                SELECT d.id FROM intake_outbox d JOIN intake_outbox r ON r.id = d.routing_receipt_id
                WHERE d.provider = o.provider AND d.channel_id = o.raw_channel_id
                  AND r.provider = d.provider AND r.channel_id = d.channel_id
                  AND d.owner_instance_id = o.owner_instance_id AND d.target_instance_id = o.owner_instance_id
                  AND d.owner_generation = o.generation AND d.routing_state = 'admitted'
                  AND d.status IN ('pending', 'claimed', 'accepted', 'spawned', 'done')
                  AND d.turn_kind = 'foreground' AND r.replay_disposition = 'registered_not_started'
                FOR UPDATE OF d, r
            );
            IF NOT detached OR project_thread_has_input(o) THEN
                UPDATE intake_session_owners SET project_run_id = NULL, project_origin_id = NULL,
                    project_handoff_id = CASE WHEN NOT detached THEN OLD.id END, updated_at = now()
                WHERE id = o.id;
                RETURN NULL;
            END IF;
        END IF;
        UPDATE intake_session_owners SET status = 'released', updated_at = now() WHERE id = o.id;
    END IF;
    RETURN NULL;
END;
$$;
