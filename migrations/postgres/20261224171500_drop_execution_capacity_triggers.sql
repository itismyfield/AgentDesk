DROP TRIGGER intake_execution_capacity ON intake_outbox;
DROP TRIGGER provider_execution_capacity ON node_execution_leases;
DROP FUNCTION guard_intake_execution_capacity();
DROP FUNCTION guard_provider_execution_capacity();
DROP FUNCTION reserve_node_execution(TEXT, TEXT, TEXT);
