ALTER TABLE session_transcripts ADD COLUMN record_ids TEXT[];
CREATE INDEX idx_session_transcripts_record_ids ON session_transcripts USING GIN (record_ids);
CREATE INDEX idx_session_transcripts_unnumbered ON session_transcripts (created_at) WHERE record_ids IS NULL;
