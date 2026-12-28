ALTER TABLE kv_meta ADD COLUMN setting_name text, ADD COLUMN scope_key text;

CREATE FUNCTION adk_setting_name(text) RETURNS text LANGUAGE sql IMMUTABLE STRICT AS $$
    SELECT substring($1 FROM '^(channel_pref:terminal|channel_pref:tuimode|discord:last_session|'
        'workspace_ops:errors|workspace_ops:input|workspace_ops:retained|dlg:ref|approved|session_choice|'
        'routine-display|routine_observation|discord_usage_footer|agy_conversation|turn_end_wip_warning|'
        'session-rotation|maintenance_job|github_sync[.]open_issues_refreshed_at):')
$$;

CREATE FUNCTION adk_setting_address() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.key IS NULL THEN
        NEW.key := NEW.setting_name || ':' || NEW.scope_key;
    ELSE
        NEW.setting_name := adk_setting_name(NEW.key);
        NEW.scope_key := substr(NEW.key, length(NEW.setting_name) + 2);
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER adk_setting_address BEFORE INSERT OR UPDATE OF key, setting_name, scope_key ON kv_meta
FOR EACH ROW EXECUTE FUNCTION adk_setting_address();

UPDATE kv_meta SET setting_name = adk_setting_name(key) WHERE adk_setting_name(key) IS NOT NULL;
CREATE INDEX kv_meta_named ON kv_meta (setting_name, scope_key) WHERE setting_name IS NOT NULL;
