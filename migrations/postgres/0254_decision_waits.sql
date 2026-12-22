ALTER TABLE decision_requests ADD COLUMN expires_at TIMESTAMPTZ;

ALTER TABLE routine_runs
    ADD COLUMN decision_request_id UUID REFERENCES decision_requests (request_id);

CREATE UNIQUE INDEX idx_routine_runs_decision_request ON routine_runs (decision_request_id)
    WHERE decision_request_id IS NOT NULL;

CREATE FUNCTION adk_notify_decision_selected() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_notify('adk_routine_due', '');
    RETURN NULL;
END;
$$;

CREATE TRIGGER adk_decision_selected_wakeup
AFTER INSERT ON decision_input_events
FOR EACH ROW WHEN (NEW.kind = 'selection')
EXECUTE FUNCTION adk_notify_decision_selected();
