-- Validate the cancellation timestamp constraint for existing outbox rows.
ALTER TABLE public.message_outbox VALIDATE CONSTRAINT message_outbox_cancelled_metadata;
