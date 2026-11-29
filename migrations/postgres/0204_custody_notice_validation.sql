ALTER TABLE message_outbox
    ADD COLUMN custody_notice_validated BOOLEAN NOT NULL DEFAULT FALSE;
