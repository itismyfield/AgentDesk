ALTER TABLE intake_outbox
    ADD COLUMN IF NOT EXISTS verified_human BOOLEAN;
