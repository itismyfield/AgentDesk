-- no-transaction
CREATE INDEX CONCURRENTLY idx_session_transcripts_letter_pairs
    ON session_transcripts USING GIN (transcript_letter_pairs(user_message || ' ' || assistant_message));
