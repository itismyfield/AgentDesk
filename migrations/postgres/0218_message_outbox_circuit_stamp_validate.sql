ALTER TABLE public.message_outbox
    VALIDATE CONSTRAINT message_outbox_circuit_stamp_complete,
    VALIDATE CONSTRAINT message_outbox_circuit_stamp_values;
