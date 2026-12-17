CREATE FUNCTION adk_notify_presence_unbound() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'UPDATE' THEN
        IF TG_TABLE_NAME = 'sessions' THEN
            IF ROW(OLD.id, OLD.session_key, OLD.provider, OLD.identity_kind, OLD.discord_token_hash,
                   OLD.channel_id, OLD.thread_channel_id, OLD.status, OLD.closed_at,
                   OLD.claude_session_id, OLD.raw_provider_session_id, OLD.active_turn_nonce,
                   OLD.active_dispatch_id, OLD.hosted_execution)
               IS NOT DISTINCT FROM
               ROW(NEW.id, NEW.session_key, NEW.provider, NEW.identity_kind, NEW.discord_token_hash,
                   NEW.channel_id, NEW.thread_channel_id, NEW.status, NEW.closed_at,
                   NEW.claude_session_id, NEW.raw_provider_session_id, NEW.active_turn_nonce,
                   NEW.active_dispatch_id, NEW.hosted_execution) THEN
                RETURN NULL;
            END IF;
        ELSIF TG_TABLE_NAME = 'routine_runs' THEN
            IF ROW(OLD.owned_tmux_session, OLD.turn_id, OLD.status, OLD.result_json ->> 'channel_id',
                   OLD.result_json ->> 'discord_thread_id', OLD.run_spec ->> 'discord_thread_id')
               IS NOT DISTINCT FROM
               ROW(NEW.owned_tmux_session, NEW.turn_id, NEW.status, NEW.result_json ->> 'channel_id',
                   NEW.result_json ->> 'discord_thread_id', NEW.run_spec ->> 'discord_thread_id') THEN
                RETURN NULL;
            END IF;
        END IF;
    END IF;
    PERFORM pg_notify('adk_presence_unbound', '');
    RETURN NULL;
END;
$$;

CREATE TRIGGER adk_presence_sessions_wakeup
AFTER INSERT OR DELETE OR UPDATE OF id, session_key, provider, identity_kind, discord_token_hash,
    channel_id, thread_channel_id, status, closed_at, claude_session_id, raw_provider_session_id,
    active_turn_nonce, active_dispatch_id, hosted_execution ON sessions
FOR EACH ROW EXECUTE FUNCTION adk_notify_presence_unbound();

CREATE TRIGGER adk_presence_aliases_wakeup
AFTER INSERT OR UPDATE OR DELETE ON session_key_aliases
FOR EACH ROW EXECUTE FUNCTION adk_notify_presence_unbound();

CREATE TRIGGER adk_presence_runs_wakeup
AFTER INSERT OR DELETE OR UPDATE OF owned_tmux_session, turn_id, status, result_json, run_spec ON routine_runs
FOR EACH ROW EXECUTE FUNCTION adk_notify_presence_unbound();
