ALTER TABLE decision_publications
    ADD COLUMN button_handles TEXT[] NOT NULL DEFAULT '{}',
    ADD COLUMN rendered TEXT,
    ADD COLUMN scan_cursor TEXT,
    ADD COLUMN scanned_at TIMESTAMPTZ,
    ADD COLUMN moderated_at TIMESTAMPTZ,
    ADD COLUMN moderation_tried_at TIMESTAMPTZ,
    ADD COLUMN moderation_error TEXT;

ALTER TABLE decision_requests
    ADD COLUMN closed_at TIMESTAMPTZ,
    ADD COLUMN conclusion TEXT,
    ADD CONSTRAINT decision_requests_close_check CHECK ((closed_at IS NULL) = (conclusion IS NULL));

ALTER TABLE decision_input_events
    ADD COLUMN request_id UUID REFERENCES decision_requests (request_id),
    ADD COLUMN option_ordinal SMALLINT,
    ADD COLUMN source_message_id TEXT UNIQUE,
    ADD COLUMN pending_text TEXT;

CREATE INDEX idx_decision_input_events_request ON decision_input_events (request_id);

CREATE TABLE decision_followups (
    followup_id UUID PRIMARY KEY,
    request_id UUID NOT NULL REFERENCES decision_requests (request_id),
    kind TEXT NOT NULL CHECK (kind IN ('reply', 'conclusion', 'notice')),
    idempotency_key TEXT NOT NULL,
    body_sha256 TEXT NOT NULL,
    reference_message_id TEXT,
    outbox_id BIGINT NOT NULL UNIQUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (request_id, kind, idempotency_key)
);
