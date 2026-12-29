DROP TABLE IF EXISTS auto_queue_phase_gates;
DROP TABLE IF EXISTS auto_queue_run_cleanup_tasks;
DROP TABLE IF EXISTS auto_queue_slots;
DROP TABLE IF EXISTS automation_candidate_iterations;
DROP TABLE IF EXISTS card_retrospectives;
DROP TABLE IF EXISTS card_review_state;
DROP TABLE IF EXISTS dispatch_outbox;
DROP FUNCTION IF EXISTS dispatch_outbox_replay_fence();
DROP TABLE IF EXISTS idempotency_keys;
DROP TABLE IF EXISTS pipeline_stages;
DROP TABLE IF EXISTS pr_tracking;
DROP TABLE IF EXISTS task_dispatches_monthly_aggregate;
DROP TABLE IF EXISTS auto_queue_entry_transitions;
DROP TABLE IF EXISTS dispatch_delivery_events;
DROP TABLE IF EXISTS dispatch_events;
DROP TABLE IF EXISTS kanban_audit_logs;
DROP TABLE IF EXISTS review_decisions;
DROP TABLE IF EXISTS review_tuning_outcomes;
DROP TABLE IF EXISTS cancel_tombstones;
DROP TABLE IF EXISTS departments;
DROP TABLE IF EXISTS issue_specs;
DROP TABLE IF EXISTS message_outbox_circuit_authority;
DROP TABLE IF EXISTS node_execution_assignments;

CREATE OR REPLACE FUNCTION node_execution_occupancy(node_id TEXT)
RETURNS TABLE(provider TEXT, channel_id TEXT) LANGUAGE sql VOLATILE AS $$
    SELECT DISTINCT provider, channel_id FROM intake_outbox
     WHERE target_instance_id = node_id
       AND status IN ('pending', 'claimed', 'accepted', 'spawned', 'dispatched')
$$;
DROP TABLE IF EXISTS node_execution_leases;
DROP TABLE IF EXISTS o_channel_homes;
DROP TABLE IF EXISTS runtime_decisions;

DROP TABLE IF EXISTS
    server_campaign_action_history,
    server_campaign_actions,
    server_campaign_attempts,
    server_campaign_definitions,
    server_campaign_events,
    server_campaign_evidence,
    server_campaign_keys,
    server_campaign_receipts,
    server_campaign_revisions,
    server_campaign_run_history,
    server_campaign_runs;

DROP TABLE IF EXISTS slo_alert_cooldowns;
DROP TABLE IF EXISTS task_notification_response_chunk;
DROP TABLE IF EXISTS task_notification_response_delivery;
DROP TABLE IF EXISTS worker_mcp_endpoints;
