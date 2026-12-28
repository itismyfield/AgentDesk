use std::sync::{Arc, atomic::AtomicUsize};

use super::super::outbound::ports;
use super::super::shared_state::{RouterPorts, RuntimePorts};
use super::super::turn_presence::typing_indicator::start_launched_turn;
use super::{SharedData, make_shared_data_for_tests_with_ports};

fn unexpected_port(port: &str) -> ! {
    panic!("unexpected DL fixture port {port}");
}

pub(in crate::services::discord) const ROUTER_PORTS: RouterPorts = RouterPorts {
    #[cfg(unix)]
    agy_compact: |_, _, _, _, _| unexpected_port("agy_compact"),
    #[cfg(unix)]
    open_conversation: |_, _, _, _, _| unexpected_port("open_conversation"),
    owner_wake: |_, _| unexpected_port("owner_wake"),
    promote_readiness_blocked: |_, _, _| Box::pin(async { false }),
    owned_original: |_, _, _, _| unexpected_port("owned_original"),
    #[cfg(unix)]
    attach_restarted_hosted_source: |_, _, _, _| unexpected_port("attach_restarted_hosted_source"),
    reset_pending: |_, _, _, _, _, _| unexpected_port("reset_pending"),
    #[cfg(unix)]
    resume_owed: |_, _| unexpected_port("resume_owed"),
    #[cfg(unix)]
    hosted_seed_permit: |_, _, _| unexpected_port("hosted_seed_permit"),
    #[cfg(unix)]
    owner_start_session_key: |_, _, _| unexpected_port("owner_start_session_key"),
};

pub(in crate::services::discord) const RUNTIME_PORTS: RuntimePorts = RuntimePorts {
    outbound: ports::outbound,
    channel: ports::channel,
    message: ports::message,
    marked_message: ports::marked_message,
    thread_starter: |_, _| unexpected_port("thread_starter"),
    user_name: ports::user_name,
    safety_refused: ports::safety_refused,
    archive_threads: ports::archive_threads,
    safety_reset: ports::safety_reset,
    typing: ports::typing,
    turn_typing: start_launched_turn,
    open_thread: ports::open_thread,
    close_thread: ports::close_thread,
    catch_up_retry_sweep: |_, _, _, _| unexpected_port("catch_up_retry_sweep"),
    #[cfg(unix)]
    consent_endpoint: super::super::recovery_engine::consent_endpoint::endpoint,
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
    make_shared_data_for_tests_with_ports(pg_pool, shutdown_remaining, ROUTER_PORTS, RUNTIME_PORTS)
}

const _: fn() -> Arc<SharedData> = make_shared_data_for_tests;
