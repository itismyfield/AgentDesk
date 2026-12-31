ALTER TABLE discord_chat_cards
    ADD COLUMN kind TEXT CHECK (kind IN ('card', 'view', 'answer')),
    ADD COLUMN question TEXT,
    ADD COLUMN original_snapshot JSONB,
    ADD COLUMN answerable_until TIMESTAMPTZ,
    ADD COLUMN answered_by TEXT CHECK (answered_by IN ('app', 'discord')),
    ADD COLUMN answer_request TEXT,
    ADD COLUMN discord_view TEXT NOT NULL DEFAULT 'card' CHECK (discord_view IN ('card', 'text', 'none'));

CREATE INDEX discord_chat_cards_app ON discord_chat_cards (created_at DESC) WHERE kind IS NOT NULL;

ALTER TABLE imsg_reply_obligations
    ADD COLUMN execution TEXT CHECK (execution IN ('reserved', 'started'));
