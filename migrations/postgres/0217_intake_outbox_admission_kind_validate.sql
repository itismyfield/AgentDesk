-- Validate admission kinds on existing intake outbox rows.
ALTER TABLE public.intake_outbox VALIDATE CONSTRAINT intake_outbox_admission_kind_check;
