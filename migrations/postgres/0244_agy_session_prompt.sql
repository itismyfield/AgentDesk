ALTER TABLE provider_session_system_prompts
    DROP CONSTRAINT provider_session_system_prompts_provider_check,
    ADD CONSTRAINT provider_session_system_prompts_provider_check
        CHECK (provider IN ('claude', 'codex', 'antigravity'));
