#![recursion_limit = "256"]
use adk_chat::services::chat::{self, *};
#[cfg(any(test, feature = "test-support"))]
pub use adk_runtime::config::test_env::panic_probe as test_env_panic_probe;
use adk_runtime::domain::ids::{ChannelId, MessageId, UserId};
use adk_runtime::domain::provider::ProviderKind;
use adk_runtime::services::provider::CancelToken;
use adk_runtime::{config, config_live_reload, db, domain, logging, runtime_layout, utils};
#[cfg(any(test, feature = "test-support"))]
use adk_test_support::test_support;
use chat::bot_runtime::{
    DEFERRED_RESTART_POLL_INTERVAL, RESTART_REPORT_FLUSH_INTERVAL, UPLOAD_CLEANUP_INTERVAL,
    UPLOAD_MAX_AGE, mark_reconcile_complete,
};
use chat::outbound::ports;
use chat::queue::spawn_turn_completion_idle_queue_listener;
use chat::session_runtime::provider_handles_channel;
use chat::settings::direct_role_binding;
use chat::settings::{check_auth, cleanup_old_uploads, load_bot_settings};
use chat::shared_state::{Messenger, RuntimeHttpCache, RuntimePorts};
use chat::status::state::EngineRuntime;
use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

mod services {
    pub(crate) use adk_chat::services::chat;
    pub(crate) use adk_engine::services::{
        dispatched_sessions, imsg_reply, queue, routines, session_resume, turn_orchestrator,
    };
    pub(crate) use adk_runtime::services::{
        agent_protocol, agy_acp, channel_roles, claude, claude_tui, cluster, codex_tui,
        hosted_admission, hosted_launch, observability, platform, process, provider,
        provider_auth_profile, provider_hosting, resident_loops, session_backend, session_host,
        settings, tmux_common, tui_input, tui_o, tui_prompt_dedupe, turn_host, turn_summary_line,
    };
}

#[path = "services/discord/connect.rs"]
pub mod connect;

const RUNTIME_PORTS: RuntimePorts = RuntimePorts {
    provider_descriptor: crate::domain::provider::ProviderKind::descriptor,
    refresh_writers: |shared, provider, config| {
        Box::pin(async move {
            connect::answer_host::resume_gateway(shared, provider, config).await;
            if config.is_some() {
                connect::answer_host::spawn_execution(shared, provider, config);
            }
        })
    },
    prepare_owner: |s| Box::pin(connect::answer_host::prepare_owner_rest(s)),
    steer_waiting: |shared, channel| {
        let drive = chat::input::start::runtime_owner_drive(shared, channel);
        Box::pin(chat::queue::input_owner::drive::steer_waiting(drive))
    },
    prepare_attachments: |pool, id, items| {
        Box::pin(chat::input::start::attachments::prepare_portable_attachments(pool, id, items))
    },
    routine_owner: chat::routine_delivery::routine_owner,
    #[cfg(unix)]
    start_observing: chat::subagent_card::start_observing,
    #[cfg(unix)]
    observe: chat::subagent_card::observe,
    auto_continue: |cache, at| Box::pin(chat::button_cards::auto_continue(cache, at)),
    messenger: |_| DISCORD_MESSENGER,
};

const DISCORD_MESSENGER: Messenger = Messenger {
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
        runtime: RUNTIME_PORTS,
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

#[cfg(any(test, feature = "test-support"))]
pub mod discord_fixture {
    use super::RUNTIME_PORTS;
    use crate::services::chat::SharedData;
    use crate::services::chat::state::make_shared_data_for_tests_with_ports;
    use std::sync::{Arc, atomic::AtomicUsize};

    pub fn make_shared_data_for_tests() -> Arc<SharedData> {
        make_shared_data_for_tests_with_storage(None)
    }

    pub fn make_shared_data_for_tests_with_storage(
        pg_pool: Option<sqlx::PgPool>,
    ) -> Arc<SharedData> {
        make_shared_data_for_tests_with_barrier(pg_pool, Arc::new(AtomicUsize::new(0)))
    }

    pub fn make_shared_data_for_tests_with_barrier(
        pg_pool: Option<sqlx::PgPool>,
        shutdown_remaining: Arc<AtomicUsize>,
    ) -> Arc<SharedData> {
        make_shared_data_for_tests_with_ports(pg_pool, shutdown_remaining, RUNTIME_PORTS)
    }
}
