ALTER TABLE routine_runs
    ADD COLUMN screen_generation BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN screen_ref UUID,
    ADD COLUMN screen_state TEXT,
    ADD COLUMN screen_expires_at TIMESTAMPTZ,
    ADD COLUMN screen_checkpoint JSONB,
    ADD COLUMN screen_quiet_until TIMESTAMPTZ,
    ADD CONSTRAINT routine_runs_screen_wait CHECK (
        screen_generation >= 0 AND (
            (screen_state IS NULL AND screen_ref IS NULL AND screen_expires_at IS NULL
                AND screen_checkpoint IS NULL AND screen_quiet_until IS NULL)
            OR (screen_state IS NOT NULL AND screen_state IN ('waiting','linked','ready')
                AND screen_generation > 0 AND screen_ref IS NOT NULL AND screen_expires_at IS NOT NULL
                AND status = 'paused' AND finished_at IS NULL AND lease_expires_at IS NULL
                AND decision_request_id IS NULL AND action IS NOT DISTINCT FROM 'pause')
        )
    );

CREATE UNIQUE INDEX idx_routine_runs_screen_ref ON routine_runs(screen_ref) WHERE screen_state IS NOT NULL;
CREATE INDEX idx_routine_runs_screen_expiry ON routine_runs(screen_expires_at) WHERE screen_state IN ('waiting','linked');
CREATE INDEX idx_routine_runs_screen_ready ON routine_runs(updated_at, routine_id) WHERE screen_state = 'ready';
