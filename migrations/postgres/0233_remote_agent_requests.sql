CREATE TABLE remote_agent_requests (
    request_id UUID PRIMARY KEY,
    discord_message_id TEXT NOT NULL UNIQUE CHECK (discord_message_id ~ '^[1-9][0-9]{0,19}$'),
    origin_guild_id TEXT NOT NULL CHECK (origin_guild_id ~ '^[1-9][0-9]{0,19}$'),
    origin_channel_id TEXT NOT NULL CHECK (origin_channel_id ~ '^[1-9][0-9]{0,19}$'),
    reply_bot_identity TEXT NOT NULL CHECK (reply_bot_identity ~ '^[1-9][0-9]{0,19}$'),
    service TEXT NOT NULL CHECK (service = 'dot'),
    peer_identity TEXT NOT NULL,
    mailbox_id TEXT NOT NULL,
    request_text TEXT,
    input_digest TEXT NOT NULL,
    accepted_at TIMESTAMPTZ NOT NULL,
    deadline_at TIMESTAMPTZ NOT NULL CHECK (deadline_at > accepted_at),
    state TEXT NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'answered', 'timed_out')),
    next_wake_at TIMESTAMPTZ,
    wake_attempts INTEGER NOT NULL DEFAULT 0 CHECK (wake_attempts >= 0),
    wake_lease UUID,
    wake_lease_until TIMESTAMPTZ,
    wake_acked_at TIMESTAMPTZ,
    reply_text TEXT,
    reply_digest TEXT,
    settled_at TIMESTAMPTZ,
    outbox_id BIGINT UNIQUE,
    discord_post_started_at TIMESTAMPTZ,
    discord_message_id_sent TEXT UNIQUE,
    delivery_state TEXT NOT NULL DEFAULT 'pending' CHECK (delivery_state IN ('pending', 'sent', 'unknown')),
    CHECK ((wake_lease IS NULL) = (wake_lease_until IS NULL)),
    CHECK ((state = 'open') = (settled_at IS NULL AND outbox_id IS NULL)),
    CHECK (state = 'open' OR (settled_at IS NOT NULL AND outbox_id IS NOT NULL)),
    CHECK (state <> 'open' OR request_text IS NOT NULL),
    CHECK ((state = 'answered') = (reply_digest IS NOT NULL)),
    CHECK ((delivery_state = 'sent') = (discord_message_id_sent IS NOT NULL))
);

CREATE INDEX remote_agent_open_deadline ON remote_agent_requests (deadline_at, request_id)
    WHERE state = 'open';
CREATE INDEX remote_agent_open_wake ON remote_agent_requests (next_wake_at, request_id)
    WHERE state = 'open' AND wake_acked_at IS NULL AND next_wake_at IS NOT NULL;
