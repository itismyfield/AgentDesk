-- One committed publication attempt per request. A posting row means the starter may exist.
CREATE TABLE decision_publications (
    request_id UUID PRIMARY KEY REFERENCES decision_requests (request_id),
    state TEXT NOT NULL DEFAULT 'posting',
    forum_id TEXT NOT NULL,
    provider_bot_id TEXT NOT NULL,
    provider_application_id TEXT NOT NULL,
    started_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    forum_thread_id TEXT UNIQUE,
    forum_message_id TEXT,
    error TEXT,
    CHECK (
        (state = 'posting' AND forum_thread_id IS NULL AND forum_message_id IS NULL AND error IS NULL)
        OR (state = 'disabled' AND forum_thread_id IS NOT NULL AND forum_message_id IS NOT NULL AND error IS NULL)
        OR (state = 'post_failed' AND forum_thread_id IS NULL AND forum_message_id IS NULL AND error IS NOT NULL)
    )
);
