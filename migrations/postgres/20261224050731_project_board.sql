ALTER TABLE github_open_issues ADD COLUMN labels TEXT[] NOT NULL DEFAULT '{}';

UPDATE projects SET repo = LOWER(repo) WHERE repo <> LOWER(repo);
UPDATE project_items SET repo = LOWER(repo) WHERE repo <> LOWER(repo);

ALTER TABLE projects
    ADD COLUMN description TEXT NOT NULL DEFAULT '',
    ADD COLUMN private BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN owner_user_id TEXT NOT NULL DEFAULT 'u_owner' REFERENCES dashboard_users (id),
    ADD COLUMN umbrella_title TEXT,
    ADD COLUMN umbrella_state TEXT CHECK (umbrella_state IN ('open', 'closed')),
    ADD COLUMN github_synced_at TIMESTAMPTZ,
    ADD COLUMN github_error TEXT,
    ADD COLUMN created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    ADD COLUMN updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    ADD CONSTRAINT projects_repo_lowercase CHECK (repo = LOWER(repo));
CREATE INDEX idx_projects_newest ON projects (created_at DESC, id DESC);

ALTER TABLE project_items
    ADD COLUMN item_seq BIGINT GENERATED ALWAYS AS IDENTITY,
    ADD COLUMN board_stage TEXT NOT NULL DEFAULT '$todo',
    ADD COLUMN stage_entered_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    ADD COLUMN sub_issue BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN issue_title TEXT,
    ADD COLUMN issue_state TEXT CHECK (issue_state IN ('open', 'closed')),
    ADD COLUMN labels TEXT[] NOT NULL DEFAULT '{}',
    ADD COLUMN assignees TEXT[] NOT NULL DEFAULT '{}',
    ADD COLUMN pr_url TEXT,
    ADD COLUMN pr_number BIGINT,
    ADD COLUMN pr_state TEXT CHECK (pr_state IN ('open', 'merged', 'closed')),
    ADD COLUMN pr_from_stage BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN hold_reason TEXT CHECK (hold_reason IN ('blocked', 'failed')),
    ADD COLUMN hold_text TEXT CHECK (char_length(hold_text) BETWEEN 1 AND 300),
    ADD COLUMN updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    ADD CONSTRAINT project_items_repo_lowercase CHECK (repo = LOWER(repo)),
    ADD CONSTRAINT project_items_hold_pair CHECK ((hold_reason IS NULL) = (hold_text IS NULL));
CREATE INDEX idx_project_items_page ON project_items (project_id, item_seq DESC);
CREATE INDEX idx_project_items_stage ON project_items (project_id, board_stage, item_seq DESC);

CREATE FUNCTION adk_shape_project_item() RETURNS trigger LANGUAGE plpgsql AS $$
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
        IF NEW.board_stage <> OLD.board_stage
           OR (NEW.issue_state = 'closed' AND OLD.issue_state IS DISTINCT FROM 'closed') THEN
            NEW.hold_reason := NULL;
            NEW.hold_text := NULL;
        END IF;
        NEW.updated_at := NOW();
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER adk_project_item_shape BEFORE INSERT OR UPDATE ON project_items
FOR EACH ROW EXECUTE FUNCTION adk_shape_project_item();
UPDATE project_items SET board_stage = board_stage;

CREATE FUNCTION adk_notify_project_items() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    touched JSONB;
BEGIN
    IF TG_OP = 'INSERT' THEN
        SELECT jsonb_agg(jsonb_build_object('project_id', n.project_id, 'id', n.id, 'op', 'created',
                   'revision', n.revision, 'board_stage', n.board_stage))
        INTO touched FROM new_rows n WHERE n.eval IS NULL;
    ELSIF TG_OP = 'DELETE' THEN
        SELECT jsonb_agg(jsonb_build_object('project_id', o.project_id, 'id', o.id, 'op', 'deleted',
                   'revision', o.revision, 'board_stage', o.board_stage))
        INTO touched FROM old_rows o WHERE o.eval IS NULL;
    ELSE
        SELECT jsonb_agg(to_jsonb(c)) INTO touched FROM (
            SELECT n.project_id, n.id, n.revision, n.board_stage,
                   CASE WHEN n.project_id = o.project_id THEN 'updated' ELSE 'created' END AS op
            FROM new_rows n JOIN old_rows o USING (item_seq)
            WHERE n.eval IS NULL AND (n.project_id, n.revision, n.status)
                  IS DISTINCT FROM (o.project_id, o.revision, o.status)
            UNION ALL
            SELECT o.project_id, o.id, o.revision, o.board_stage, 'deleted'
            FROM new_rows n JOIN old_rows o USING (item_seq)
            WHERE n.eval IS NULL AND n.project_id <> o.project_id) c;
    END IF;
    PERFORM CASE WHEN s.touched_rows > 50
        THEN adk_notify_dashboard('project', s.project_id, s.project_id, 'updated', s.project_revision, NULL)
        ELSE adk_notify_dashboard('project_item', s.id, s.project_id, s.op, s.revision,
                                  jsonb_build_object('board_stage', s.board_stage)) END
    FROM (SELECT t.project_id, t.id, t.op, t.revision, t.board_stage, p.revision AS project_revision,
                 COUNT(*) OVER (PARTITION BY t.project_id) AS touched_rows
          FROM jsonb_to_recordset(touched)
               AS t(project_id TEXT, id TEXT, op TEXT, revision BIGINT, board_stage TEXT)
          JOIN projects p ON p.id = t.project_id) s;
    RETURN NULL;
END;
$$;
CREATE TRIGGER adk_project_items_added AFTER INSERT ON project_items
REFERENCING NEW TABLE AS new_rows FOR EACH STATEMENT EXECUTE FUNCTION adk_notify_project_items();
CREATE TRIGGER adk_project_items_changed AFTER UPDATE ON project_items
REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows
FOR EACH STATEMENT EXECUTE FUNCTION adk_notify_project_items();
CREATE TRIGGER adk_project_items_removed AFTER DELETE ON project_items
REFERENCING OLD TABLE AS old_rows FOR EACH STATEMENT EXECUTE FUNCTION adk_notify_project_items();

CREATE FUNCTION adk_notify_project() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM adk_notify_dashboard('project', NEW.id, NEW.id,
        CASE TG_OP WHEN 'INSERT' THEN 'created' ELSE 'updated' END, NEW.revision, NULL);
    RETURN NULL;
END;
$$;
CREATE TRIGGER adk_project_created AFTER INSERT ON projects
FOR EACH ROW EXECUTE FUNCTION adk_notify_project();
CREATE TRIGGER adk_project_changed AFTER UPDATE ON projects
FOR EACH ROW WHEN (
    (OLD.revision, OLD.control, OLD.pipeline_revision, OLD.stage_owners, OLD.umbrella_title,
     OLD.umbrella_state, OLD.github_error, OLD.github_synced_at IS NULL)
    IS DISTINCT FROM
    (NEW.revision, NEW.control, NEW.pipeline_revision, NEW.stage_owners, NEW.umbrella_title,
     NEW.umbrella_state, NEW.github_error, NEW.github_synced_at IS NULL))
EXECUTE FUNCTION adk_notify_project();

CREATE FUNCTION adk_notify_item_decision() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM adk_notify_dashboard('project_item', i.id, i.project_id, 'updated', i.revision,
                                 jsonb_build_object('board_stage', i.board_stage))
    FROM decision_requests d
    JOIN stage_runs r ON r.id = d.stage_run_id
    JOIN project_items i ON i.uid = r.item_uid
    WHERE d.request_id = NEW.request_id AND i.eval IS NULL;
    RETURN NULL;
END;
$$;
CREATE TRIGGER adk_item_decision_asked AFTER INSERT ON decision_requests
FOR EACH ROW WHEN (NEW.stage_run_id IS NOT NULL) EXECUTE FUNCTION adk_notify_item_decision();
CREATE TRIGGER adk_item_decision_closed AFTER UPDATE OF closed_at ON decision_requests
FOR EACH ROW WHEN (OLD.closed_at IS DISTINCT FROM NEW.closed_at) EXECUTE FUNCTION adk_notify_item_decision();
CREATE TRIGGER adk_item_decision_chosen AFTER INSERT ON decision_input_events
FOR EACH ROW WHEN (NEW.kind = 'selection') EXECUTE FUNCTION adk_notify_item_decision();

CREATE FUNCTION adk_notify_agent_working() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    before_id TEXT;
    after_id TEXT;
BEGIN
    IF TG_OP <> 'INSERT' THEN
        IF OLD.closed_at IS NULL AND OLD.status IN ('turn_active', 'awaiting_bg') THEN
            before_id := OLD.agent_id;
        END IF;
    END IF;
    IF TG_OP <> 'DELETE' THEN
        IF NEW.closed_at IS NULL AND NEW.status IN ('turn_active', 'awaiting_bg') THEN
            after_id := NEW.agent_id;
        END IF;
    END IF;
    IF before_id IS DISTINCT FROM after_id THEN
        PERFORM adk_notify_dashboard('agent', a.id, NULL, 'updated', NULL,
            jsonb_build_object('working', EXISTS (
                SELECT 1 FROM sessions s WHERE s.agent_id = a.id AND s.closed_at IS NULL
                  AND s.status IN ('turn_active', 'awaiting_bg')
                  AND s.last_heartbeat > NOW() - INTERVAL '5 minutes')))
        FROM unnest(ARRAY[before_id, after_id]) AS a(id) WHERE a.id IS NOT NULL;
    END IF;
    RETURN NULL;
END;
$$;
CREATE TRIGGER adk_agent_working AFTER INSERT OR DELETE OR UPDATE OF status, closed_at, agent_id ON sessions
FOR EACH ROW EXECUTE FUNCTION adk_notify_agent_working();
