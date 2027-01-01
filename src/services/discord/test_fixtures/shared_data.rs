use crate::services::chat::SharedData;
use crate::services::chat::catch_up::RUNTIME_PORTS;
use crate::services::chat::state::make_shared_data_for_tests_with_ports;
use std::sync::{Arc, atomic::AtomicUsize};

pub fn make_shared_data_for_tests() -> Arc<SharedData> {
    make_shared_data_for_tests_with_storage(None)
}

pub fn make_shared_data_for_tests_with_storage(pg_pool: Option<sqlx::PgPool>) -> Arc<SharedData> {
    make_shared_data_for_tests_with_barrier(pg_pool, Arc::new(AtomicUsize::new(0)))
}

pub fn make_shared_data_for_tests_with_barrier(
    pg_pool: Option<sqlx::PgPool>,
    shutdown_remaining: Arc<AtomicUsize>,
) -> Arc<SharedData> {
    make_shared_data_for_tests_with_ports(pg_pool, shutdown_remaining, RUNTIME_PORTS)
}
