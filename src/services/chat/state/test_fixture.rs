use std::sync::{Arc, atomic::AtomicUsize};

use super::super::shared_state::{Messenger, RuntimeHttpCache, RuntimePorts};
use super::{SharedData, make_shared_data_for_tests_with_ports, test_rest};

fn unexpected_port(port: &str) -> ! {
    panic!("unexpected DL fixture port {port}");
}

fn offline<T>(cache: &RuntimeHttpCache, port: &str, empty: T) -> T {
    if cache.gateway.get().is_some()
        || cache.cached_bot_token.get().is_some()
        || test_rest::current().is_some()
    {
        unexpected_port(port);
    }
    empty
}

fn no_http<T>(cache: &RuntimeHttpCache, port: &str) -> Result<T, String> {
    offline(cache, port, Err("no http".to_string()))
}

pub(in crate::services::chat) const RUNTIME_PORTS: RuntimePorts = RuntimePorts {
    provider_descriptor: crate::domain::provider::ProviderKind::descriptor,
    refresh_writers: |_, _, _| unexpected_port("refresh_writers"),
    prepare_owner: |_| unexpected_port("prepare_owner"),
    steer_waiting: |shared, channel| {
        use crate::services::chat::input::start::provider_dispatch::owner_input;
        use crate::services::chat::queue::input_owner::drive;
        Box::pin(drive::steer_waiting(owner_input::drive(shared, channel)))
    },
    prepare_attachments: |_, _, _| unexpected_port("prepare_attachments"),
    queue_reaction_failed: |channel, shared, message| {
        Box::pin(crate::services::chat::outbound::reaction_control::ensure_queue_reaction_or_fallback_http(channel, shared, message, false))
    },
    routine_owner: |cache| offline(cache, "routine_owner", None),
    #[cfg(unix)]
    start_observing: || {},
    #[cfg(unix)]
    observe: |_, _, _| {},
    messenger: |_| MESSENGER,
};

pub(in crate::services::chat) const MESSENGER: Messenger = Messenger {
    post_url: crate::services::chat::messenger::post_url,
    fallback_notice: |cache| offline(cache, "fallback_notice", None),
    deliver_card: |_, _, _, _| unexpected_port("deliver_card"),
    draw_card: |cache, _, _, _| Box::pin(async move { offline(cache, "draw_card", Ok(())) }),
    provider_sender: |shared, _, _| {
        if shared.health_registry().is_some() {
            unexpected_port("provider_sender");
        }
        Box::pin(async move { None })
    },
    outbound: |shared, token| match token {
        Some(hash) => {
            if crate::services::chat::settings::resolve_discord_token_by_hash(hash).is_some() {
                unexpected_port("outbound");
            }
            None
        }
        None => offline(&shared.http, "outbound", None),
    },
    channel: |cache, _| offline(cache, "channel", None),
    message: |cache, _| Box::pin(async move { no_http(cache, "message") }),
    marked_message: |cache, _| {
        Box::pin(async move { no_http(cache, "marked_message").map_err(|error| (error, false)) })
    },
    thread_starter: |cache, _| Box::pin(async move { offline(cache, "thread_starter", None) }),
    original: |cache, _| Box::pin(async move { offline(cache, "original", Err("unavailable")) }),
    user_name: |cache, _| Box::pin(async move { offline(cache, "user_name", None) }),
    safety_refused: |cache, _, _| offline(cache, "safety_refused", ()),
    archive_threads: |cache, _| offline(cache, "archive_threads", ()),
    safety_reset: |_| None,
    typing: |cache, _| Box::pin(async move { no_http(cache, "typing") }),
    open_thread: |cache, _, _, _| {
        Box::pin(async move { no_http(cache, "open_thread").map_err(|error| (0, error)) })
    },
    close_thread: |cache, _| Box::pin(async move { no_http(cache, "close_thread") }),
};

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
