CREATE FUNCTION adk_notify_stored_turn() RETURNS TRIGGER LANGUAGE plpgsql AS $$
BEGIN
    PERFORM adk_notify_dashboard('turn', NEW.turn_id, NULL, 'updated', NULL,
        jsonb_build_object('agent_id', NEW.agent_id, 'channel_id', NEW.channel_id, 'running', FALSE));
    RETURN NULL;
END;
$$;

CREATE TRIGGER adk_turn_stored AFTER INSERT ON session_transcripts
FOR EACH ROW EXECUTE FUNCTION adk_notify_stored_turn();
