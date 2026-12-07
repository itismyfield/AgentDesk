-- no-transaction
-- Routine receipt lookups filter by owned_tmux_session with = ANY($1).
-- CONCURRENTLY requires a single statement outside a transaction.
-- Omitting IF NOT EXISTS prevents recording this migration over an invalid index
-- left by a failed concurrent build. Drop that index concurrently before retrying.
CREATE INDEX CONCURRENTLY idx_routine_runs_owned_tmux_session
    ON routine_runs (owned_tmux_session);
