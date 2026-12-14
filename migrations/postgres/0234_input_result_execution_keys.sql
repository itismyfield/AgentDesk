ALTER TABLE turns ADD COLUMN input_result_proof JSONB;
ALTER TABLE turns_archive ADD COLUMN input_result_proof JSONB;
ALTER TABLE session_transcripts ADD COLUMN input_result_key TEXT;
ALTER TABLE session_transcripts_archive ADD COLUMN input_result_key TEXT;
