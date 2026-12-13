DROP TABLE IF EXISTS scheduled_external_delivery_outbox;
DROP TABLE IF EXISTS scheduled_message_deliveries;
DROP TABLE IF EXISTS scheduled_messages;
DROP TABLE IF EXISTS scheduled_message_context_snapshots;

DROP FUNCTION IF EXISTS agentdesk_scrub_terminal_scheduled_provider_targets();
DROP FUNCTION IF EXISTS agentdesk_assert_scheduled_discord_mention_consumer_v1_ready();
DROP FUNCTION IF EXISTS agentdesk_require_scheduled_discord_mention_consumer_v1();
DROP FUNCTION IF EXISTS agentdesk_require_scheduled_image_consumer_v1();
