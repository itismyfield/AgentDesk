CREATE TABLE remote_agent_requests (
    request_id UUID PRIMARY KEY,
    discord_message_id TEXT NOT NULL UNIQUE CHECK (discord_message_id ~ '^[1-9][0-9]{0,19}$'),
    origin_guild_id TEXT NOT NULL CHECK (origin_guild_id ~ '^[1-9][0-9]{0,19}$'),
    origin_channel_id TEXT NOT NULL CHECK (origin_channel_id ~ '^[1-9][0-9]{0,19}$'),
    reply_bot_identity TEXT NOT NULL CHECK (reply_bot_identity ~ '^[1-9][0-9]{0,19}$'),
    service TEXT NOT NULL,
    home_node TEXT NOT NULL,
    mailbox TEXT NOT NULL,
    request_text TEXT,
    input_digest TEXT NOT NULL,
    accepted_at TIMESTAMPTZ NOT NULL,
    deadline_at TIMESTAMPTZ NOT NULL CHECK (deadline_at > accepted_at),
    state TEXT NOT NULL DEFAULT 'registered'
        CHECK (state IN ('registered', 'progress', 'final', 'timed_out', 'registration_failed', 'delivery_unknown')),
    wake_started_at TIMESTAMPTZ,
    wake_accepted BOOLEAN NOT NULL DEFAULT FALSE,
    progress_digests TEXT[] NOT NULL DEFAULT '{}',
    progress_outbox_ids BIGINT[] NOT NULL DEFAULT '{}',
    reply_text TEXT,
    terminal_digest TEXT,
    settled_at TIMESTAMPTZ,
    outbox_id BIGINT UNIQUE,
    CHECK (cardinality(progress_digests) = cardinality(progress_outbox_ids)),
    CHECK (NOT wake_accepted OR wake_started_at IS NOT NULL),
    CHECK (state <> 'delivery_unknown' OR (wake_started_at IS NOT NULL AND NOT wake_accepted)),
    CHECK ((state IN ('registered', 'progress')) = (settled_at IS NULL)),
    CHECK ((settled_at IS NULL) = (outbox_id IS NULL)),
    CHECK (settled_at IS NOT NULL OR request_text IS NOT NULL),
    CHECK ((settled_at IS NULL) = (terminal_digest IS NULL))
);

CREATE INDEX remote_agent_open_deadline ON remote_agent_requests (deadline_at, request_id)
    WHERE settled_at IS NULL;
CREATE INDEX remote_agent_open_wake ON remote_agent_requests (home_node, mailbox, accepted_at, request_id)
    WHERE settled_at IS NULL AND wake_started_at IS NULL;
CREATE INDEX remote_agent_progress_owner ON remote_agent_requests USING GIN (progress_outbox_ids);
