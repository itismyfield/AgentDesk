ALTER TABLE remote_agent_requests ADD COLUMN external_call_log JSONB;
ALTER TABLE remote_agent_delivery_batches ADD COLUMN external_call_log JSONB;
