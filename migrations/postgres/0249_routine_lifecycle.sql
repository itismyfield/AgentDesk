ALTER TABLE routines
    ADD COLUMN wake_on_check BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN one_shot BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN expires_at TIMESTAMPTZ,
    ADD CONSTRAINT routines_wake_lifecycle_check CHECK (
        (NOT (wake_on_check OR one_shot) OR
            (agent_id IS NOT NULL AND COALESCE(execution_mode, 'thread') IN ('channel', 'thread')))
        AND (NOT wake_on_check OR (script_ref IS NOT NULL AND runner #> '{$adk,hook}' IS NULL))
    );
