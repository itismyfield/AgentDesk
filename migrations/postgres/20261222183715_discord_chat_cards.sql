DROP TABLE IF EXISTS a2ui_fallback_parts;
DROP TABLE IF EXISTS discord_a2ui_cards;
DROP TABLE IF EXISTS a2ui_unit_projection;

CREATE TABLE discord_chat_cards (
    card_token TEXT PRIMARY KEY,
    channel_id BIGINT NOT NULL,
    parent_channel_id BIGINT,
    agent_id TEXT NOT NULL,
    provider TEXT NOT NULL,
    card_message_id BIGINT UNIQUE NOT NULL,
    snapshot JSONB NOT NULL,
    revision BIGINT NOT NULL DEFAULT 0,
    displayed_revision BIGINT NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'closed')),
    pending_origin TEXT,
    pending_user_id BIGINT,
    pending_payload JSONB,
    delivery_state TEXT NOT NULL DEFAULT 'idle' CHECK (delivery_state IN ('idle','pending','confirmed','unknown')),
    expires_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX discord_chat_cards_recovery ON discord_chat_cards (provider, created_at)
    WHERE delivery_state = 'pending' OR (delivery_state IN ('confirmed','idle') AND displayed_revision < revision);
