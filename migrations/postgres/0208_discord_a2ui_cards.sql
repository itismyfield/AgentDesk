CREATE TABLE a2ui_unit_projection (
    unit_key JSONB PRIMARY KEY,
    decision TEXT NOT NULL CHECK (decision IN ('keep', 'hide_v1')),
    hide JSONB CHECK (jsonb_typeof(hide) = 'object'),
    CHECK ((decision = 'hide_v1') = (hide IS NOT NULL))
);

CREATE TABLE discord_a2ui_cards (
    unit_key JSONB NOT NULL REFERENCES a2ui_unit_projection (unit_key),
    block_index BIGINT NOT NULL CHECK (block_index >= 0),
    status TEXT NOT NULL DEFAULT 'await_body'
        CHECK (status IN ('await_body', 'claimed', 'posted', 'fallback_pending')),
    body_message_id TEXT,
    card_message_id TEXT UNIQUE,
    snapshot JSONB NOT NULL,
    revision BIGINT NOT NULL DEFAULT 0 CHECK (revision >= 0),
    original_json TEXT NOT NULL,
    original_fence TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (unit_key, block_index),
    CHECK (status NOT IN ('claimed', 'posted') OR body_message_id IS NOT NULL),
    CHECK (status <> 'await_body' OR body_message_id IS NULL),
    CHECK ((status = 'posted') = (card_message_id IS NOT NULL))
);

CREATE TABLE a2ui_fallback_parts (
    unit_key JSONB NOT NULL,
    block_index BIGINT NOT NULL,
    part_index BIGINT NOT NULL CHECK (part_index >= 0),
    payload TEXT NOT NULL,
    message_id TEXT UNIQUE,
    PRIMARY KEY (unit_key, block_index, part_index),
    FOREIGN KEY (unit_key, block_index)
        REFERENCES discord_a2ui_cards (unit_key, block_index)
);
