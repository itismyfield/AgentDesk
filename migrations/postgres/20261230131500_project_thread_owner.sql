ALTER TABLE intake_session_owners ADD COLUMN project_run_id uuid;
CREATE UNIQUE INDEX project_thread_owner ON intake_session_owners (project_run_id)
    WHERE project_run_id IS NOT NULL AND status = 'active';

CREATE FUNCTION release_project_thread_owner() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' OR NEW.state NOT IN ('consumed', 'started')
       OR NEW.evidence->'cancel' = 'true'::jsonb OR NEW.evidence->'released' = 'true'::jsonb
       OR (OLD.node_id, OLD.control_epoch, OLD.executor, OLD.evidence->>'parent', OLD.evidence->>'thread_id')
          IS DISTINCT FROM
          (NEW.node_id, NEW.control_epoch, NEW.executor, NEW.evidence->>'parent', NEW.evidence->>'thread_id')
    THEN
        UPDATE intake_session_owners SET status = 'released', updated_at = now()
        WHERE project_run_id = OLD.id AND status = 'active';
    END IF;
    RETURN NULL;
END;
$$;

CREATE TRIGGER release_project_thread_owner AFTER UPDATE OR DELETE ON stage_runs
    FOR EACH ROW WHEN (OLD.evidence ? 'thread_id') EXECUTE FUNCTION release_project_thread_owner();
