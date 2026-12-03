CREATE TABLE discord_remote_o_holds (
    provider TEXT NOT NULL,
    token_hash TEXT NOT NULL,
    channel_id TEXT NOT NULL,
    source_id TEXT NOT NULL,
    deadline TIMESTAMPTZ NOT NULL,
    retry_at TIMESTAMPTZ,
    warned BOOLEAN NOT NULL DEFAULT FALSE,
    completed BOOLEAN NOT NULL DEFAULT FALSE,
    closed BOOLEAN NOT NULL DEFAULT FALSE,
    PRIMARY KEY (provider, token_hash, channel_id, source_id)
);

CREATE INDEX discord_remote_o_holds_due
    ON discord_remote_o_holds (provider, token_hash, deadline) WHERE NOT closed;
