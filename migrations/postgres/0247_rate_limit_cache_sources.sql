CREATE TABLE rate_limit_cache_external (
    provider TEXT NOT NULL CHECK (provider IN ('claude', 'codex')),
    profile_id TEXT NOT NULL,
    data JSONB,
    captured_at_millis BIGINT,
    observed_at_millis BIGINT NOT NULL CHECK (observed_at_millis > 0),
    available BOOLEAN NOT NULL,
    PRIMARY KEY (provider, profile_id),
    CHECK (
        (NOT available AND data IS NULL AND captured_at_millis IS NULL)
        OR (
            data IS NOT NULL AND captured_at_millis IS NOT NULL
            AND captured_at_millis > 0 AND captured_at_millis <= observed_at_millis
        )
    )
);

CREATE VIEW rate_limit_cache_sources AS
SELECT provider, profile_id, data, fetched_at,
       'direct'::TEXT AS source, 600 AS stale_sec, NULL::BIGINT AS captured_at_millis, TRUE AS available
FROM rate_limit_cache
UNION ALL
SELECT provider, profile_id, data::TEXT, captured_at_millis / 1000 AS fetched_at,
       'external'::TEXT AS source, 1800 AS stale_sec, captured_at_millis, available
FROM rate_limit_cache_external
WHERE captured_at_millis IS NOT NULL;

CREATE FUNCTION rate_limit_cache_at(now_millis BIGINT, direct_stale_sec BIGINT)
RETURNS TABLE (provider TEXT, profile_id TEXT, data TEXT, fetched_at BIGINT,
               source TEXT, stale_sec INTEGER, captured_at_millis BIGINT, available BOOLEAN, stale BOOLEAN)
LANGUAGE SQL STABLE
AS $$
    SELECT DISTINCT ON (c.provider, c.profile_id)
        c.provider, c.profile_id, c.data, c.fetched_at, c.source, c.stale_sec,
        c.captured_at_millis, c.available, c.stale
    FROM (
        SELECT r.*,
            CASE WHEN r.source = 'external'
                THEN NOT r.available OR r.captured_at_millis - now_millis > 30000
                     OR now_millis - r.captured_at_millis >= r.stale_sec * 1000
                     OR NOT EXISTS (
                         SELECT 1 FROM jsonb_array_elements(r.data::JSONB->'buckets') AS b(value)
                         WHERE jsonb_typeof(b.value->'utilization') = 'number'
                           AND ((b.value->>'reset') IS NULL OR (b.value->>'reset')::BIGINT > now_millis / 1000)
                     )
                ELSE COALESCE(now_millis / 1000 - r.fetched_at > direct_stale_sec, TRUE)
            END AS stale
        FROM rate_limit_cache_sources r
    ) c
    ORDER BY c.provider, c.profile_id,
        CASE
            WHEN c.source = 'external' AND NOT c.stale THEN 0
            WHEN c.source = 'direct' THEN 1
            ELSE 2
        END
$$;
