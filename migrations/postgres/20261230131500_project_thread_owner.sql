ALTER TABLE intake_session_owners ADD COLUMN project_run_id uuid, ADD COLUMN project_origin_id text;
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

CREATE FUNCTION finish_project_thread_turn() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE intake_session_owners SET status = 'released', updated_at = now()
    WHERE project_run_id IS NOT NULL AND status = 'active'
      AND raw_channel_id = COALESCE(NEW.thread_id, NEW.channel_id) AND provider = NEW.provider
      AND project_origin_id = ANY(NEW.consumed_origin_ids);
    RETURN NULL;
END;
$$;

CREATE TRIGGER finish_project_thread_turn
    AFTER INSERT OR UPDATE OF terminal_outcome, terminal_confirmed_at, consumed_origin_ids ON turns
    FOR EACH ROW WHEN (NEW.terminal_outcome IS NOT NULL AND NEW.terminal_confirmed_at IS NOT NULL
        AND cardinality(NEW.consumed_origin_ids) > 0)
    EXECUTE FUNCTION finish_project_thread_turn();
