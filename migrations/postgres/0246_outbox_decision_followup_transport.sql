ALTER TABLE message_outbox
    DROP CONSTRAINT message_outbox_transport_state_check,
    ADD CONSTRAINT message_outbox_transport_state_check
        CHECK (
            transport_state IS NULL
            OR (
                transport_state IN ('posting', 'acked', 'unknown')
                AND (source, reason_code) IN (
                    ('routine-runtime', 'routine_failure_incident'),
                    ('routine-runtime', 'routine_input'),
                    ('decision_followup', 'decision_followup')
                )
            )
        );
