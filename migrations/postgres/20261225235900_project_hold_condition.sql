ALTER TABLE project_items ADD COLUMN hold_condition JSONB;
UPDATE project_items SET hold_condition = '{"kind":"human"}' WHERE hold_reason IS NOT NULL;
ALTER TABLE project_items ADD CONSTRAINT project_items_hold_condition_pair
    CHECK ((hold_reason IS NULL) = (hold_condition IS NULL));

CREATE OR REPLACE FUNCTION adk_shape_project_item() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.status IN ('draft', 'waiting', 'ready') THEN
        NEW.board_stage := '$todo';
    ELSIF NEW.status IN ('done', 'failed', 'cancelled') THEN
        NEW.board_stage := '$done';
    END IF;
    IF TG_OP = 'UPDATE' THEN
        IF (NEW.repo, NEW.issue_number) IS DISTINCT FROM (OLD.repo, OLD.issue_number) THEN
            NEW.sub_issue := false;
            NEW.issue_title := NULL;
            NEW.issue_state := NULL;
            NEW.labels := '{}';
            NEW.assignees := '{}';
            NEW.pr_url := NULL;
            NEW.pr_number := NULL;
            NEW.pr_state := NULL;
            NEW.pr_from_stage := false;
            NEW.pending_parent := NULL;
        ELSIF NEW.project_id <> OLD.project_id THEN
            NEW.sub_issue := false;
        END IF;
        IF NEW.board_stage <> OLD.board_stage THEN
            NEW.stage_entered_at := NOW();
            NEW.revision := OLD.revision + 1;
        END IF;
        IF NEW.board_stage = '$done'
           OR (NEW.issue_state = 'closed' AND OLD.issue_state IS DISTINCT FROM 'closed') THEN
            NEW.hold_reason := NULL;
            NEW.hold_text := NULL;
        END IF;
        NEW.updated_at := NOW();
    END IF;
    IF NEW.hold_reason IS NULL THEN NEW.hold_condition := NULL; END IF;
    RETURN NEW;
END;
$$;
