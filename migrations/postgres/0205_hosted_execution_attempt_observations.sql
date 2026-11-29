-- Append-only observations of an existing launch. They grant no recovery or selector authority.
CREATE TABLE hosted_execution_attempt_observations (
    session_row_id BIGINT NOT NULL,
    execution_nonce TEXT NOT NULL,
    fact TEXT NOT NULL,
    observed_at TIMESTAMPTZ NOT NULL,
    requested_native_session_id TEXT,
    provider_root TEXT,
    launch_mode TEXT,
    PRIMARY KEY (session_row_id, execution_nonce, fact)
);
