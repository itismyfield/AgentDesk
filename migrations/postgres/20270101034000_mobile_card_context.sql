ALTER TABLE discord_chat_cards
    ADD COLUMN after_turn_id TEXT,
    ADD COLUMN fragment_message_ids BIGINT[] NOT NULL DEFAULT '{}';

CREATE INDEX discord_chat_cards_app_page
    ON discord_chat_cards (created_at DESC, card_token ASC) WHERE kind IS NOT NULL;
CREATE INDEX discord_chat_cards_fragment_ids
    ON discord_chat_cards USING GIN (fragment_message_ids);
