SET LOCAL lock_timeout = '5s';
SET LOCAL search_path = public, pg_temp;
LOCK TABLE public.agents, public._sqlx_migrations IN ACCESS EXCLUSIVE MODE;
ALTER TABLE pg_temp.keep_channel ADD PRIMARY KEY (id), ADD UNIQUE (keep_id),
    ADD CHECK (keep_id ~ '^[1-9][0-9]{0,19}$' AND keep_id::numeric <= 18446744073709551615);

DO $$
BEGIN
    IF NOT EXISTS (SELECT FROM _sqlx_migrations WHERE version = 20261230020517 AND success
                   AND checksum = decode('24454095d8d7876ca8e842f34296ca645c83e0f7b50f048c99db4b2ff4da659267afc4ef3e994f3d74e18c741165d931','hex'))
       OR EXISTS (SELECT FROM _sqlx_migrations WHERE version = 20261230132413 OR NOT success)
       OR EXISTS (SELECT FROM agents a FULL JOIN pg_temp.keep_channel k USING (id)
                  WHERE a.id IS NULL OR k.id IS NULL) THEN
        RAISE EXCEPTION 'Unexpected migration history or agent roster';
    END IF;
    IF EXISTS (
        SELECT FROM agents a JOIN pg_temp.keep_channel k USING (id)
        CROSS JOIN LATERAL (
            SELECT count(*) AS present, bool_or(btrim(v) = k.keep_id) AS matched
            FROM (
                VALUES (a.discord_channel_id), (a.discord_channel_alt), (a.discord_channel_cc), (a.discord_channel_cdx)
                UNION ALL SELECT value FROM jsonb_each_text(a.provider_channels)
            ) bindings(v)
            WHERE nullif(btrim(v), '') IS NOT NULL
        ) s
        WHERE (k.keep_id IS NULL AND s.present > 0) OR (k.keep_id IS NOT NULL AND s.matched IS NOT TRUE)
    ) THEN
        RAISE EXCEPTION 'Choice does not match an old binding';
    END IF;
END $$;

CREATE TABLE public.i12551_history AS SELECT version, checksum FROM _sqlx_migrations;
CREATE TABLE public.i12551_before AS
    SELECT a.id, a.discord_channel_id, a.discord_channel_alt, a.discord_channel_cc, a.discord_channel_cdx,
           a.provider_channels, k.keep_id
    FROM agents a JOIN pg_temp.keep_channel k USING (id);
ALTER TABLE public.i12551_before ADD PRIMARY KEY (id);
INSERT INTO public.kv_meta (setting_name, scope_key, value)
SELECT 'i12551_handover', b.keep_id || ':' || b.id,
       jsonb_build_object('moved_at', statement_timestamp(), 'sources', jsonb_agg(DISTINCT btrim(v)))::text
FROM public.i12551_before b
CROSS JOIN LATERAL (
    VALUES (b.discord_channel_id), (b.discord_channel_alt), (b.discord_channel_cc), (b.discord_channel_cdx)
    UNION ALL SELECT value FROM jsonb_each_text(b.provider_channels)
) AS bindings(v)
WHERE btrim(v) <> b.keep_id AND btrim(v) ~ '^[1-9][0-9]*$'
GROUP BY b.id, b.keep_id;
UPDATE agents a SET discord_channel_id = k.keep_id, discord_channel_alt = NULL,
    discord_channel_cc = NULL, discord_channel_cdx = NULL, provider_channels = NULL
FROM pg_temp.keep_channel k WHERE a.id = k.id;
