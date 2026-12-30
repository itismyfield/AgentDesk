ALTER TABLE intake_session_owners ADD COLUMN project_run_id uuid, ADD COLUMN project_origin_id text,
    ADD COLUMN project_handoff_id uuid;
CREATE UNIQUE INDEX project_thread_owner ON intake_session_owners (project_run_id)
    WHERE project_run_id IS NOT NULL AND status = 'active';

CREATE FUNCTION release_project_thread_owner() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' OR NEW.state IN ('reserved', 'unknown')
       OR NEW.outcome IN ('cancelled', 'not_started', 'stopped')
       OR (NEW.outcome IN ('errored', 'superseded') AND NEW.evidence->>'turn_id' IS NULL)
       OR NEW.evidence->'cancel' = 'true'::jsonb OR NEW.evidence->'released' = 'true'::jsonb
       OR (OLD.node_id, OLD.executor, OLD.evidence->>'parent', OLD.evidence->>'thread_id')
          IS DISTINCT FROM
          (NEW.node_id, NEW.executor, NEW.evidence->>'parent', NEW.evidence->>'thread_id')
    THEN
        UPDATE intake_session_owners SET status = 'released', updated_at = now()
        WHERE project_run_id = OLD.id AND status = 'active';
    END IF;
    RETURN NULL;
END;
$$;

CREATE TRIGGER release_project_thread_owner AFTER UPDATE OR DELETE ON stage_runs
    FOR EACH ROW WHEN (OLD.evidence ? 'thread_id') EXECUTE FUNCTION release_project_thread_owner();

CREATE FUNCTION project_thread_has_input(o intake_session_owners)
RETURNS boolean LANGUAGE SQL STABLE AS $$
    SELECT EXISTS (
        SELECT FROM intake_outbox d JOIN intake_outbox r ON r.id = d.routing_receipt_id
        CROSS JOIN LATERAL (SELECT 'discord:' || d.channel_id || ':' || d.user_msg_id AS key) msg
        WHERE d.provider = o.provider AND d.channel_id = o.raw_channel_id
          AND r.provider = d.provider AND r.channel_id = d.channel_id
          AND d.target_instance_id = o.owner_instance_id AND d.owner_instance_id = o.owner_instance_id
          AND d.owner_generation = o.generation AND d.routing_state = 'admitted'
          AND (r.replay_disposition = 'registered_not_started'
               OR r.replay_disposition = 'started_unclassified' AND NOT EXISTS (
                   SELECT FROM turns WHERE terminal_confirmed_at IS NOT NULL AND (turn_id = msg.key
                       OR consumed_origin_ids && ARRAY[msg.key, 'dlg:' || msg.key || '#delivered'])
                   UNION ALL
                   SELECT FROM turns_archive WHERE terminal_confirmed_at IS NOT NULL AND (turn_id = msg.key
                       OR consumed_origin_ids && ARRAY[msg.key, 'dlg:' || msg.key || '#delivered'])
               ))
    )
$$;

CREATE FUNCTION finish_project_thread_turn() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    owner_row intake_session_owners;
BEGIN
    SELECT * INTO owner_row FROM intake_session_owners
    WHERE project_run_id IS NOT NULL AND status = 'active'
      AND raw_channel_id = COALESCE(NEW.thread_id, NEW.channel_id) AND provider = NEW.provider
      AND project_origin_id = ANY(NEW.consumed_origin_ids)
    FOR UPDATE;
    IF FOUND THEN
        IF project_thread_has_input(owner_row) THEN
            UPDATE intake_session_owners SET project_handoff_id = project_run_id,
                project_run_id = NULL, project_origin_id = NULL, updated_at = now()
            WHERE project_run_id = owner_row.project_run_id AND status = 'active';
        ELSE
            UPDATE intake_session_owners SET status = 'released', updated_at = now()
            WHERE project_run_id = owner_row.project_run_id AND status = 'active';
        END IF;
    END IF;
    RETURN NULL;
END;
$$;

CREATE TRIGGER finish_project_thread_turn
    AFTER INSERT OR UPDATE OF terminal_outcome, terminal_confirmed_at, consumed_origin_ids ON turns
    FOR EACH ROW WHEN (NEW.terminal_outcome IS NOT NULL AND NEW.terminal_confirmed_at IS NOT NULL
        AND cardinality(NEW.consumed_origin_ids) > 0)
    EXECUTE FUNCTION finish_project_thread_turn();
