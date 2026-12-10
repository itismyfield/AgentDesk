-- no-transaction
CREATE INDEX CONCURRENTLY idx_intake_outbox_execution_authority
    ON intake_outbox (provider, channel_id, owner_instance_id, owner_generation, id DESC)
    WHERE routing_receipt_id IS NOT NULL;
