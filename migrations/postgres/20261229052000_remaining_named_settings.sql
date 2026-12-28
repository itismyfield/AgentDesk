CREATE OR REPLACE FUNCTION adk_setting_name(text) RETURNS text LANGUAGE sql IMMUTABLE STRICT AS $$
    SELECT substring($1 FROM '^(channel_pref:terminal|channel_pref:tuimode|channel_pref:terminal_move|discord:last_session|'
        'workspace_ops:errors|workspace_ops:input|workspace_ops:retained|dlg:ref|approved|session_choice|'
        'routine-display|routine_observation|discord_usage_footer|agy_conversation|agy_window|turn_end_wip_warning|'
        'session-rotation|maintenance_job|github_sync[.]open_issues_refreshed_at):')
$$;

UPDATE kv_meta SET setting_name = adk_setting_name(key)
WHERE adk_setting_name(key) IN ('agy_window', 'channel_pref:terminal_move');
