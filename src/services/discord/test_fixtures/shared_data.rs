use crate::services::chat::SharedData;
use crate::services::chat::state::make_shared_data_for_tests_with_ports;
use crate::services::chat::{
    self,
    outbound::ports,
    shared_state::{Messenger, RuntimePorts},
    status,
};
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
    messenger: |_| ADAPTER_MESSENGER,
    ..chat::state::test_fixture::RUNTIME_PORTS
};

pub(in crate::services::chat) const ADAPTER_MESSENGER: Messenger = Messenger {
    fallback_notice: chat::terminal::notice_gateway::fallback_notice_sender,
    deliver_card: |s, p, c, e| Box::pin(chat::terminal::notice_gateway::deliver_card(s, p, c, e)),
    provider_sender: |s, p, c| {
        Box::pin(chat::terminal::notice_gateway::channel_provider_sender(
            s, p, c,
        ))
    },
    outbound: ports::outbound,
    channel: ports::channel,
    message: ports::message,
    marked_message: ports::marked_message,
    thread_starter: chat::input::receive::thread_starter,
    user_name: ports::user_name,
    safety_refused: ports::safety_refused,
    archive_threads: ports::archive_threads,
    safety_reset: ports::safety_reset,
    typing: ports::typing,
    open_thread: ports::open_thread,
    close_thread: ports::close_thread,
};

pub fn new_registry() -> status::HealthRegistry {
    use chat::outbound::bot_http::{BotHandles, clients};
    use chat::outbound::channel::turn_io;
    use chat::shared_state::{RegistryMessenger, RegistryPorts};
    use chat::status::{HealthRegistry, reply_bots};
    let handles = Arc::new(BotHandles::default());
    HealthRegistry::with_ports(RegistryPorts {
        api_timestamps: handles.api_slots(),
        clients: Box::new(handles),
        runtime: ADAPTER_FIXTURE_PORTS,
        init: |r| reply_bots::init_utility_bots(clients(r)),
        reply: |r, c| reply_bots::init_reply_bots(clients(r), c),
        identity: |r, role| Box::pin(clients(r).utility_bot_user_id_resolution(role)),
        messenger: |_| RegistryMessenger {
            routine: |r, bot| Box::pin(chat::routine_delivery::routine_bot(clients(r), bot)),
            edit_delegation: |r, origin, worker, details| {
                Box::pin(chat::delegation_card::edit(r, origin, worker, details))
            },
            channel: |r, bot| {
                Box::pin(async move {
                    let http = clients(r)
                        .resolve_bot_http(bot)
                        .await
                        .map_err(|(_, body)| body)?;
                    Ok(turn_io(&http))
                })
            },
            delete: chat::outbound::registry::delete,
            handoff: chat::outbound::registry::handoff,
        },
    })
}
