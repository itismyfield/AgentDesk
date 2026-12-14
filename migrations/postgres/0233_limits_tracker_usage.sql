ALTER TABLE rate_limit_cache
    ADD COLUMN quota_binding_version BIGINT NOT NULL DEFAULT 0 CHECK (quota_binding_version >= 0),
    ADD COLUMN quota_binding_verified BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN direct_binding_version BIGINT NOT NULL DEFAULT 0 CHECK (direct_binding_version >= 0),
    ADD COLUMN direct_source TEXT CHECK (direct_source IN ('direct_subscription', 'direct_api')),
    ADD COLUMN tracker_installation UUID,
    ADD COLUMN tracker_binding_version BIGINT,
    ADD COLUMN tracker_captured_ms BIGINT CHECK (tracker_captured_ms > 0),
    ADD COLUMN tracker_checked_ms BIGINT,
    ADD COLUMN tracker_available BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN tracker_sample JSONB;
