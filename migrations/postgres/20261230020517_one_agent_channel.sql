LOCK TABLE agents IN ACCESS EXCLUSIVE MODE;

DO $$
BEGIN
    IF EXISTS (
        SELECT a.id
        FROM agents a
        CROSS JOIN LATERAL (
            VALUES (a.discord_channel_id), (a.discord_channel_alt),
                   (a.discord_channel_cc), (a.discord_channel_cdx)
            UNION ALL
            SELECT value FROM jsonb_each_text(a.provider_channels)
        ) AS bindings(address)
        GROUP BY a.id
        HAVING count(DISTINCT CASE WHEN btrim(address) ~ '^[0-9]+$' THEN COALESCE(NULLIF(ltrim(btrim(address), '0'), ''), '0') ELSE NULLIF(btrim(address), '') END) > 1
    ) THEN
        RAISE EXCEPTION 'Select one channel per agent before migrating and retain the old bindings for rollback';
    END IF;
END $$;

UPDATE agents a SET discord_channel_id = COALESCE(
    NULLIF(btrim(discord_channel_id), ''), NULLIF(btrim(discord_channel_cc), ''),
    NULLIF(btrim(discord_channel_cdx), ''), NULLIF(btrim(discord_channel_alt), ''),
    (SELECT min(NULLIF(btrim(value), '')) FROM jsonb_each_text(a.provider_channels))
);

CREATE UNIQUE INDEX agents_one_channel ON agents (
    (CASE WHEN btrim(discord_channel_id) ~ '^[0-9]+$'
          THEN COALESCE(NULLIF(ltrim(btrim(discord_channel_id), '0'), ''), '0')
          ELSE btrim(discord_channel_id) END)
)
    WHERE NULLIF(btrim(discord_channel_id), '') IS NOT NULL;

ALTER TABLE agents DROP COLUMN discord_channel_alt, DROP COLUMN discord_channel_cc,
    DROP COLUMN discord_channel_cdx, DROP COLUMN provider_channels;
