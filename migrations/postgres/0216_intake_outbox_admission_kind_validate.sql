-- Validate admission kinds on existing intake outbox rows.
ALTER TABLE intake_outbox VALIDATE CONSTRAINT intake_outbox_admission_kind_check;
