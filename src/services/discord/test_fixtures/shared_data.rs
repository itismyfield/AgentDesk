use crate::services::chat::SharedData;
use crate::services::chat::state::make_shared_data_for_tests_with_ports;
use crate::services::chat::{self, messenger, shared_state::RuntimePorts, status};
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
    make_shared_data_for_tests_with_ports(pg_pool, shutdown_remaining, ADAPTER_FIXTURE_PORTS)
}

const ADAPTER_FIXTURE_PORTS: RuntimePorts = RuntimePorts {
    prepare_attachments: |pool, id, items| {
        Box::pin(chat::input::start::attachments::prepare_portable_attachments(pool, id, items))
    },
    routine_owner: chat::routine_delivery::routine_owner,
    #[cfg(unix)]
    start_observing: chat::subagent_card::start_observing,
    #[cfg(unix)]
    observe: chat::subagent_card::observe,
    auto_continue: |cache, at| Box::pin(chat::button_cards::auto_continue(cache, at)),
    messenger: |_| messenger::DISCORD_MESSENGER,
    ..chat::state::test_fixture::RUNTIME_PORTS
};

pub fn new_registry() -> status::HealthRegistry {
    messenger::registry(ADAPTER_FIXTURE_PORTS)
}
