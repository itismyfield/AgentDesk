ALTER TABLE decision_requests
    ADD COLUMN IF NOT EXISTS campaign_wait JSONB;
