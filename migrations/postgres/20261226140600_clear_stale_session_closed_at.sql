UPDATE sessions
SET closed_at = NULL
WHERE last_heartbeat > closed_at;
