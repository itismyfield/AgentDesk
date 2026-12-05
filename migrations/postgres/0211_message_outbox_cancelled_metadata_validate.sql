-- Validate the cancellation timestamp constraint for existing outbox rows.
ALTER TABLE message_outbox VALIDATE CONSTRAINT message_outbox_cancelled_metadata;
