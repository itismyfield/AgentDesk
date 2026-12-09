-- no-transaction
CREATE INDEX CONCURRENTLY idx_sessions_legacy_identity
    ON sessions (provider, channel_id)
    WHERE identity_kind IS NULL AND discord_token_hash IS NULL;
