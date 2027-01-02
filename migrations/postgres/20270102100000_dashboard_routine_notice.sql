CREATE FUNCTION adk_notify_dashboard_routine() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    previous TEXT;
BEGIN
    IF NEW.status IN ('succeeded', 'skipped', 'paused') THEN
        SELECT status INTO previous FROM routine_runs
        WHERE routine_id = NEW.routine_id AND id <> NEW.id AND started_at <= NEW.started_at
        ORDER BY started_at DESC, created_at DESC, id DESC LIMIT 1;
    END IF;
    IF NEW.status IN ('failed', 'interrupted') OR previous IN ('failed', 'interrupted') THEN
        PERFORM adk_notify_dashboard('routine', NEW.routine_id, NULL, 'updated', NULL, NULL);
    END IF;
    RETURN NULL;
END;
$$;
CREATE TRIGGER adk_dashboard_routine_added AFTER INSERT ON routine_runs
FOR EACH ROW WHEN (NEW.status <> 'running') EXECUTE FUNCTION adk_notify_dashboard_routine();
CREATE TRIGGER adk_dashboard_routine_ended AFTER UPDATE OF status ON routine_runs
FOR EACH ROW WHEN (OLD.status IS DISTINCT FROM NEW.status AND NEW.status <> 'running')
EXECUTE FUNCTION adk_notify_dashboard_routine();
