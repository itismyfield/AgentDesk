ALTER TABLE decision_requests ADD COLUMN blocking BOOLEAN NOT NULL DEFAULT FALSE;

ALTER TABLE decision_followups
    DROP CONSTRAINT decision_followups_kind_check,
    ALTER COLUMN outbox_id DROP NOT NULL,
    ADD COLUMN send_status TEXT,
    ADD COLUMN send_reason TEXT,
    ADD CONSTRAINT decision_followups_kind_check CHECK (kind IN ('reply','conclusion','notice','imessage')),
    ADD CONSTRAINT decision_followups_transport CHECK (
        (kind = 'imessage' AND outbox_id IS NULL AND send_status IS NOT NULL AND send_reason IS NOT NULL AND
            send_status IN ('sent','failed','uncertain','skipped'))
        OR
        (kind <> 'imessage' AND outbox_id IS NOT NULL AND send_status IS NULL AND send_reason IS NULL)
    );

CREATE UNIQUE INDEX decision_followups_one_imessage ON decision_followups (request_id) WHERE kind = 'imessage';
