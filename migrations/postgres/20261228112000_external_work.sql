ALTER TABLE remote_agent_requests
    ADD COLUMN work_owner TEXT,
    ADD COLUMN work_decision UUID UNIQUE REFERENCES decision_requests(request_id),
    ADD COLUMN work_provider TEXT,
    ADD COLUMN work_link BIGINT,
    ADD COLUMN work_reads TIMESTAMPTZ[] NOT NULL DEFAULT '{}',
    ADD COLUMN collected_at TIMESTAMPTZ,
    DROP CONSTRAINT remote_agent_origin_check,
    DROP CONSTRAINT remote_agent_outbox_check,
    ADD CONSTRAINT remote_agent_origin_check CHECK (
        num_nonnulls(discord_message_id, origin_guild_id, origin_channel_id, reply_bot_identity)
          = CASE WHEN caller_agent_id IS NULL AND work_owner IS NULL THEN 4 ELSE 0 END
        AND num_nonnulls(work_owner,work_provider,work_decision) IN (0,3)
        AND (work_owner IS NULL OR (caller_agent_id IS NULL AND wake_started_at IS NULL))),
    ADD CONSTRAINT remote_agent_outbox_check CHECK (
        (caller_agent_id IS NULL AND work_owner IS NULL AND settled_at IS NOT NULL) = (outbox_id IS NOT NULL));
CREATE UNIQUE INDEX remote_agent_open_work ON remote_agent_requests ((true))
    WHERE work_owner IS NOT NULL AND settled_at IS NULL;
