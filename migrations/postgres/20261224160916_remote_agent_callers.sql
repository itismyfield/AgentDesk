ALTER TABLE remote_agent_requests
    ADD COLUMN caller_agent_id TEXT CHECK (caller_agent_id <> ''),
    ALTER COLUMN discord_message_id DROP NOT NULL,
    ALTER COLUMN origin_guild_id DROP NOT NULL,
    ALTER COLUMN origin_channel_id DROP NOT NULL,
    ALTER COLUMN reply_bot_identity DROP NOT NULL;

DO $$
DECLARE
    settled_outbox_check TEXT;
BEGIN
    SELECT c.conname INTO STRICT settled_outbox_check
    FROM pg_constraint c
    WHERE c.conrelid = 'remote_agent_requests'::regclass AND c.contype = 'c'
      AND (SELECT array_agg(a.attname::text ORDER BY a.attname::text) FROM pg_attribute a
           WHERE a.attrelid = c.conrelid AND a.attnum = ANY(c.conkey)) = ARRAY['outbox_id', 'settled_at'];
    EXECUTE format('ALTER TABLE remote_agent_requests DROP CONSTRAINT %I', settled_outbox_check);
END;
$$;

ALTER TABLE remote_agent_requests
    ADD CONSTRAINT remote_agent_origin_check CHECK (
        num_nonnulls(discord_message_id, origin_guild_id, origin_channel_id, reply_bot_identity)
            = CASE WHEN caller_agent_id IS NULL THEN 4 ELSE 0 END),
    ADD CONSTRAINT remote_agent_outbox_check CHECK (
        (caller_agent_id IS NULL AND settled_at IS NOT NULL) = (outbox_id IS NOT NULL));

CREATE UNIQUE INDEX remote_agent_open_call ON remote_agent_requests (caller_agent_id, service)
    WHERE caller_agent_id IS NOT NULL AND settled_at IS NULL;
