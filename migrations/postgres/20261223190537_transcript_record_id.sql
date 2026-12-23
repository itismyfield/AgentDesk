ALTER TABLE session_transcripts ADD COLUMN record_id TEXT;
CREATE INDEX idx_session_transcripts_record_id ON session_transcripts (record_id, created_at);
