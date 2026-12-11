-- Validate the dispatched clock requirement for existing rows.
ALTER TABLE public.intake_outbox VALIDATE CONSTRAINT intake_outbox_dispatched_requires_clock;
