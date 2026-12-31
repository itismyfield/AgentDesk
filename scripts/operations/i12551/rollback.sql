SET LOCAL lock_timeout = '5s';
SET LOCAL search_path = public, pg_temp;
LOCK TABLE public.agents, public._sqlx_migrations, public.i12551_before, public.i12551_history
    IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT FROM (SELECT * FROM _sqlx_migrations WHERE version <> 20261230132413) m
               FULL JOIN i12551_history h USING (version)
               WHERE m.checksum IS DISTINCT FROM h.checksum OR NOT m.success)
       OR EXISTS (SELECT FROM agents a FULL JOIN i12551_before b USING (id)
                  WHERE a.id IS NULL OR b.id IS NULL OR a.discord_channel_id IS DISTINCT FROM b.keep_id) THEN
        RAISE EXCEPTION 'History or bindings changed, reconcile before rollback';
    END IF;
    IF EXISTS (SELECT FROM _sqlx_migrations WHERE version = 20261230132413) THEN
        DELETE FROM _sqlx_migrations WHERE version = 20261230132413 AND success
            AND checksum = decode('8c46b244777ee08b4b0b29d2f8a5a179676938a5c2771afc2f22b7cb3ef3d6a28eccf5fa951a5dda91ddbc358271ffdf','hex');
        IF NOT FOUND THEN
            RAISE EXCEPTION 'Unexpected one-channel checksum or dirty migration';
        END IF;
        LOCK TABLE public.kv_meta IN SHARE ROW EXCLUSIVE MODE;
        CREATE TABLE IF NOT EXISTS public.i12551_channel_ai_archive (
            rollback_at timestamptz NOT NULL DEFAULT transaction_timestamp(),
            entry jsonb NOT NULL
        );
        WITH removed AS (
            DELETE FROM public.kv_meta WHERE setting_name = 'channel_ai' RETURNING *
        )
        INSERT INTO public.i12551_channel_ai_archive (entry) SELECT to_jsonb(removed) FROM removed;
        DROP INDEX public.agents_one_channel;
        ALTER TABLE agents ADD COLUMN discord_channel_alt text, ADD COLUMN discord_channel_cc text,
            ADD COLUMN discord_channel_cdx text, ADD COLUMN provider_channels jsonb;
    ELSIF EXISTS (SELECT FROM agents WHERE discord_channel_alt IS NOT NULL OR discord_channel_cc IS NOT NULL
                  OR discord_channel_cdx IS NOT NULL OR provider_channels IS NOT NULL) THEN
        RAISE EXCEPTION 'Old bindings changed after preparation';
    END IF;
END $$;

UPDATE agents a SET discord_channel_id = b.discord_channel_id, discord_channel_alt = b.discord_channel_alt,
    discord_channel_cc = b.discord_channel_cc, discord_channel_cdx = b.discord_channel_cdx,
    provider_channels = b.provider_channels
FROM i12551_before b WHERE a.id = b.id;
DO $$
BEGIN
    IF EXISTS (SELECT FROM agents a JOIN i12551_before b USING (id)
               WHERE ROW(a.discord_channel_id,a.discord_channel_alt,a.discord_channel_cc,a.discord_channel_cdx,a.provider_channels)
               IS DISTINCT FROM ROW(b.discord_channel_id,b.discord_channel_alt,b.discord_channel_cc,b.discord_channel_cdx,b.provider_channels)) THEN
        RAISE EXCEPTION 'Rollback comparison failed';
    END IF;
END $$;
DELETE FROM public.kv_meta k USING public.i12551_before b
WHERE k.setting_name = 'i12551_handover' AND k.scope_key = b.keep_id || ':' || b.id;
DROP TABLE public.i12551_before, public.i12551_history;
