CREATE TABLE remote_agent_delivery_batches (
    outbox_id BIGINT PRIMARY KEY,
    request_id UUID, publication_id UUID UNIQUE,
    notice_for UUID UNIQUE REFERENCES remote_agent_delivery_batches(publication_id),
    CHECK (num_nonnulls(request_id, publication_id, notice_for) = 1),
    channel TEXT NOT NULL, guild TEXT NOT NULL, bot TEXT NOT NULL, digest TEXT NOT NULL,
    part_count INTEGER NOT NULL CHECK (part_count BETWEEN 1 AND 6),
    confirmed TEXT[] NOT NULL DEFAULT '{}' CHECK (cardinality(confirmed) <= part_count),
    started_at TIMESTAMPTZ, accepted_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    confirmed_at TIMESTAMPTZ
);
