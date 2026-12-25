ALTER TABLE o_piece_delivery
    DROP CONSTRAINT o_piece_delivery_failure_check,
    ADD CONSTRAINT o_piece_delivery_failure_check CHECK (
        failure IN ('not_found', 'unknown_at_cap', 'rejected', 'cap', 'cap_unknown', 'excluded')
    );
