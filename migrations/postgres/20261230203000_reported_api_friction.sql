INSERT INTO api_friction_issues (
    fingerprint, repo_id, endpoint, friction_type, title, body, issue_number,
    issue_url, event_count, first_event_at, last_event_at
)
SELECT fingerprint, 'itismyfield/AgentDesk', MIN(endpoint), MIN(friction_type),
       'API 불편 신고', 'Refs #12963', 12963,
       'https://github.com/itismyfield/AgentDesk/issues/12963',
       COUNT(*), MIN(created_at), MAX(created_at)
FROM api_friction_events
WHERE created_at <= TIMESTAMPTZ '2026-12-30 20:22:00+09'
GROUP BY fingerprint
ON CONFLICT (fingerprint) DO NOTHING;
