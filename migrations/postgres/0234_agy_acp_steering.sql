CREATE TABLE agy_acp_steering (
    channel_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    turn_nonce UUID NOT NULL,
    execution_nonce UUID NOT NULL,
    relay_log UUID NOT NULL,
    original TEXT NOT NULL,
    PRIMARY KEY (channel_id, message_id)
);

CREATE INDEX agy_acp_steering_episode
    ON agy_acp_steering (channel_id, turn_id, turn_nonce, execution_nonce);
