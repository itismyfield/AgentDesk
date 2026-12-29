use std::sync::{Arc, atomic::AtomicUsize};

use super::super::shared_state::RuntimePorts;
use super::{SharedData, make_shared_data_for_tests_with_ports};

fn unexpected_port(port: &str) -> ! {
    panic!("unexpected DL fixture port {port}");
}

pub(in crate::services::discord) const RUNTIME_PORTS: RuntimePorts = RuntimePorts {
    thread_starter: |_, _| unexpected_port("thread_starter"),
    ..super::super::catch_up::RUNTIME_PORTS
};

pub fn make_shared_data_for_tests() -> Arc<SharedData> {
    make_shared_data_for_tests_with_storage(None)
}

pub fn make_shared_data_for_tests_with_storage(pg_pool: Option<sqlx::PgPool>) -> Arc<SharedData> {
    make_shared_data_for_tests_with_barrier(pg_pool, Arc::new(AtomicUsize::new(0)))
}

pub(in crate::services) fn make_shared_data_for_tests_with_barrier(
    pg_pool: Option<sqlx::PgPool>,
    shutdown_remaining: Arc<AtomicUsize>,
) -> Arc<SharedData> {
    make_shared_data_for_tests_with_ports(pg_pool, shutdown_remaining, RUNTIME_PORTS)
}

const _: fn() -> Arc<SharedData> = make_shared_data_for_tests;
