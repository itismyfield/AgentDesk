UPDATE sessions SET status = 'disconnected'
WHERE provider = 'antigravity' AND status = 'idle'
  AND hosted_execution->>'state' = 'retired' AND active_turn_nonce IS NULL;
