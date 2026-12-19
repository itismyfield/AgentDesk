ALTER TABLE message_outbox
    DROP CONSTRAINT message_outbox_transport_state_check,
    ADD CONSTRAINT message_outbox_transport_state_check
        CHECK (
            transport_state IS NULL
            OR (
                transport_state IN ('posting', 'acked', 'unknown')
                AND source = 'routine-runtime'
                AND reason_code IN ('routine_failure_incident', 'routine_input')
            )
        );

DROP TRIGGER trg_outbox_transport_guard_delete_v1 ON message_outbox;

CREATE TRIGGER trg_outbox_transport_guard_delete_v1
    BEFORE DELETE ON message_outbox FOR EACH ROW
    WHEN (
        OLD.transport_state IS NOT NULL
        AND (
            OLD.source = 'routine-runtime' AND OLD.reason_code = 'routine_input'
            AND OLD.transport_state = 'acked' AND OLD.status = 'sent'
            AND OLD.created_at < NOW() - INTERVAL '30 days'
            AND (OLD.dedupe_key IS NULL OR OLD.dedupe_expires_at <= NOW())
        ) IS NOT TRUE
    )
    EXECUTE FUNCTION agentdesk_guard_outbox_transport_v1();
