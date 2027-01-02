CREATE INDEX idx_routine_runs_pending_answers ON routine_runs(started_at, id)
    WHERE status = 'succeeded' AND action = 'agent' AND result_json->>'answer_state' = 'pending';
CREATE INDEX idx_routine_runs_unnoticed_answer_failures ON routine_runs(updated_at, id)
    WHERE status = 'failed' AND error = 'routine_answer_failed'
      AND result_json->>'answer_state' = 'failed' AND discord_log_status IS NULL;
