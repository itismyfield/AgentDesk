CREATE TABLE discord_a2ui_cards (
    channel_id TEXT NOT NULL,
    source_message_key TEXT NOT NULL,
    surface_id TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'claimed' CHECK (status IN ('claimed', 'posted', 'failed')),
    card_message_id TEXT UNIQUE,
    snapshot JSONB NOT NULL,
    revision BIGINT NOT NULL DEFAULT 0 CHECK (revision >= 0),
    original_json TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (channel_id, source_message_key, surface_id),
    CHECK ((status = 'posted') = (card_message_id IS NOT NULL))
);
