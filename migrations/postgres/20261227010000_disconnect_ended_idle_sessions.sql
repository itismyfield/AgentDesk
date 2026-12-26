CREATE OR REPLACE FUNCTION session_idle_status(s sessions, execution JSONB, ending_turn TEXT DEFAULT NULL)
RETURNS TEXT LANGUAGE sql STABLE AS $$
    SELECT CASE WHEN (execution IS NULL OR execution->>'state' = 'retired')
        AND ((s).active_turn_nonce IS NULL OR (s).active_turn_nonce = ending_turn)
        AND (s).active_dispatch_id IS NULL AND (s).active_children = 0
        AND NOT replay_session_held((s).current_replay_receipt_id, (s).active_dispatch_id)
        AND NOT EXISTS (
            SELECT 1 FROM intake_outbox i
            WHERE i.channel_id IN ((s).channel_id, (s).thread_channel_id)
              AND (i.status IN ('pending', 'claimed', 'accepted', 'spawned', 'dispatched') OR i.routing_state = 'held')
        ) THEN 'disconnected' ELSE 'idle' END
$$;

UPDATE sessions s SET status = 'disconnected'
WHERE status = 'idle' AND (last_heartbeat IS NULL OR last_heartbeat < NOW() - INTERVAL '1 day')
  AND session_idle_status(s, hosted_execution) = 'disconnected';
