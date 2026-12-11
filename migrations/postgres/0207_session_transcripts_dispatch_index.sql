-- no-transaction
-- Dispatch completion checks look up transcript responses by dispatch_id.
-- Keep a single statement so the concurrent build runs outside a transaction.
-- A failed build can leave an invalid index. Drop it concurrently before retrying.
CREATE INDEX CONCURRENTLY idx_session_transcripts_dispatch_id
    ON session_transcripts USING btree (dispatch_id);
