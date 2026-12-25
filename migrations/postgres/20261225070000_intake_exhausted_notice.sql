ALTER TABLE intake_outbox ADD COLUMN exhausted_notice_outbox_id BIGINT;
UPDATE intake_outbox SET exhausted_notice_outbox_id = 0
 WHERE status = 'failed_pre_accept'
   AND (completed_at IS NULL OR completed_at < NOW() - INTERVAL '1 day');
