CREATE TABLE hosted_resume_targets (
    session_id BIGINT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    target_version BIGINT GENERATED ALWAYS AS IDENTITY,
    evidence JSONB NOT NULL,
    PRIMARY KEY (session_id, target_version)
);

CREATE TABLE hosted_resume_plans (
    session_id BIGINT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    original_ticket TEXT NOT NULL,
    original_generation TEXT NOT NULL,
    clear_generation BIGINT NOT NULL,
    target_version BIGINT,
    next_mode TEXT NOT NULL CHECK (next_mode IN ('resume', 'fresh')),
    resume_remaining SMALLINT NOT NULL DEFAULT 2,
    fresh_remaining SMALLINT NOT NULL DEFAULT 1,
    create_recovery_remaining SMALLINT NOT NULL DEFAULT 1,
    deadline TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (session_id, original_ticket, original_generation),
    FOREIGN KEY (session_id, target_version) REFERENCES hosted_resume_targets(session_id, target_version)
);

CREATE TABLE hosted_resume_attempt_auth (
    session_id BIGINT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    execution_nonce TEXT NOT NULL,
    native_session_id TEXT NOT NULL,
    profile TEXT NOT NULL,
    provider_root TEXT,
    PRIMARY KEY (session_id, execution_nonce)
);
