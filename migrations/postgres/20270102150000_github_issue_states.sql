CREATE TABLE github_issue_states (
    repo_id TEXT NOT NULL,
    issue_number BIGINT NOT NULL,
    state TEXT NOT NULL,
    state_reason TEXT,
    title TEXT NOT NULL DEFAULT '',
    observed_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (repo_id, issue_number)
);
