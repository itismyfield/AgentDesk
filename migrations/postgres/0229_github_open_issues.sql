CREATE TABLE IF NOT EXISTS github_open_issues (
    repo_id TEXT NOT NULL,
    issue_number BIGINT NOT NULL,
    title TEXT NOT NULL,
    url TEXT NOT NULL,
    observed_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (repo_id, issue_number)
);
