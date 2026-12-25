ALTER TABLE routines
    ADD COLUMN source_message_url TEXT,
    ADD CONSTRAINT routines_source_message_requester_check CHECK (
        source_message_url IS NULL OR (
            (requester_channel_id IS NULL OR requester_channel_id = split_part(source_message_url, '/', 6)) AND
            (requester_agent_id IS NULL OR requester_agent_id IS NOT DISTINCT FROM agent_id)
        )
    );
