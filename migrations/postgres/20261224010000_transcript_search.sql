ALTER TABLE session_transcripts DROP COLUMN search_tsv;
ALTER TABLE session_transcripts ADD COLUMN search_tsv TSVECTOR GENERATED ALWAYS AS (
    to_tsvector('simple', left(user_message, 65536) || ' ' || left(assistant_message, 65536))
) STORED;
CREATE INDEX idx_session_transcripts_search_tsv ON session_transcripts USING GIN(search_tsv);
