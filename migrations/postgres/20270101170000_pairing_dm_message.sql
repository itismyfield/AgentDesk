ALTER TABLE user_session_pairings
    ADD COLUMN dm_bot_id TEXT,
    ADD COLUMN dm_channel_id TEXT,
    ADD COLUMN dm_message_id TEXT;

ALTER TABLE mobile_pairings
    ADD COLUMN dm_bot_id TEXT,
    ADD COLUMN dm_channel_id TEXT,
    ADD COLUMN dm_message_id TEXT;
