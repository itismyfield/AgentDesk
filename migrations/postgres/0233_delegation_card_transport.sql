CREATE INDEX idx_session_transcripts_archive_turn_id
    ON session_transcripts_archive(turn_id);

ALTER TABLE message_outbox
    DROP CONSTRAINT message_outbox_transport_state_check,
    ADD CONSTRAINT message_outbox_transport_state_check CHECK (
        transport_state IS NULL
        OR (
            transport_state IN ('posting', 'acked', 'unknown')
            AND (
                (source = 'routine-runtime' AND reason_code = 'routine_failure_incident')
                OR (source = 'lifecycle_notifier' AND reason_code IN ('delegation.accept', 'delegation.result'))
            ) IS TRUE
        )
    );
