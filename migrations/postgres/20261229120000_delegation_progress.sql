CREATE OR REPLACE FUNCTION adk_notify_delegation_result() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_TABLE_NAME = 'turns' THEN
        INSERT INTO audit_logs(entity_type,entity_id,action,actor)
        SELECT 'delegation_result', a.detail->>'original',
               'progress (turn ' || NEW.turn_id || ')', 'delegation-result-publisher'
          FROM audit_logs a
         WHERE a.entity_type='delegation_target' AND a.entity_id=ANY(NEW.consumed_origin_ids)
           AND a.detail->>'original'=ANY(NEW.consumed_origin_ids);
    END IF;
    IF TG_TABLE_NAME IN ('turns','kv_meta') THEN
        PERFORM pg_notify('adk_project_engine', '');
    END IF;
    PERFORM pg_notify('adk_delegation_result', '');
    RETURN NULL;
END;
$$;

CREATE TRIGGER adk_delegation_task_wakeup
AFTER INSERT ON task_notification_card_state
FOR EACH ROW WHEN (NEW.provider='codex' AND starts_with(NEW.event_key,'tool:'))
EXECUTE FUNCTION adk_notify_delegation_result();

CREATE TRIGGER adk_delegation_answer_wakeup
AFTER INSERT OR UPDATE OF events_json ON session_transcripts
FOR EACH ROW WHEN (starts_with(NEW.turn_id,'claude-run:') OR starts_with(NEW.turn_id,'discord:'))
EXECUTE FUNCTION adk_notify_delegation_result();
