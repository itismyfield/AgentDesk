CREATE OR REPLACE FUNCTION replay_dispatch_blocked(p_dispatch_id TEXT) RETURNS BOOLEAN
LANGUAGE sql STABLE AS $$
    SELECT CASE WHEN p_dispatch_id IS NULL THEN FALSE ELSE EXISTS (
        SELECT 1 FROM task_dispatches d
         WHERE d.id = p_dispatch_id
           AND replay_disposition_blocks_rerun(d.replay_disposition)
    ) END
$$;

CREATE OR REPLACE FUNCTION replay_session_held(p_receipt_id BIGINT, p_dispatch_id TEXT)
RETURNS BOOLEAN LANGUAGE sql STABLE AS $$
    SELECT replay_dispatch_blocked(p_dispatch_id)
        OR CASE WHEN p_receipt_id IS NULL THEN FALSE ELSE EXISTS (
            SELECT 1 FROM intake_outbox r
             WHERE r.id = p_receipt_id
               AND replay_disposition_blocks_rerun(r.replay_disposition)
        ) END
$$;
