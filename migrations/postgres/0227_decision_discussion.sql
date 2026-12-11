ALTER TABLE decision_publications
    DROP CONSTRAINT decision_publications_check,
    ADD COLUMN button_handles TEXT[] NOT NULL DEFAULT '{}',
    ADD COLUMN reply_cursor TEXT,
    ADD CONSTRAINT decision_publications_state_receipt CHECK (
        (state = 'posting' AND forum_thread_id IS NULL AND forum_message_id IS NULL AND error IS NULL)
        OR (state IN ('disabled', 'activating', 'open', 'selected', 'closed')
            AND forum_thread_id IS NOT NULL AND forum_message_id IS NOT NULL AND error IS NULL)
        OR (state = 'post_failed' AND forum_thread_id IS NULL AND forum_message_id IS NULL AND error IS NOT NULL)
    );

ALTER TABLE decision_input_events
    ADD COLUMN request_id UUID REFERENCES decision_requests (request_id),
    ADD COLUMN option_ordinal SMALLINT,
    ADD COLUMN source_message_id TEXT UNIQUE,
    ADD COLUMN pending_text TEXT;

CREATE INDEX decision_input_events_request ON decision_input_events (request_id, admission_sequence)
    WHERE request_id IS NOT NULL;
