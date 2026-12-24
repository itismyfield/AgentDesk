ALTER TABLE routines
    ADD COLUMN requester_user_id TEXT,
    ADD COLUMN requester_agent_id TEXT,
    ADD COLUMN requester_channel_id TEXT;
