#![recursion_limit = "256"]
#[macro_use(log_command_received, log_info_event)]
extern crate adk_chat;
use adk_chat::services::chat::{self, *};
#[cfg(any(test, feature = "test-support"))]
pub use adk_runtime::config::test_env::panic_probe as test_env_panic_probe;
use adk_runtime::domain::ids::{ChannelId, MessageId, UserId};
use adk_runtime::domain::provider::ProviderKind;
use adk_runtime::services::provider::CancelToken;
use adk_runtime::{
    config, config_live_reload, db, domain, logging, receipt, runtime_layout, utils,
};
#[cfg(any(test, feature = "test-support"))]
use adk_test_support::test_support;
use chat::bot_runtime::{
    DEFERRED_RESTART_POLL_INTERVAL, RESTART_REPORT_FLUSH_INTERVAL, UPLOAD_CLEANUP_INTERVAL,
    UPLOAD_MAX_AGE, mark_reconcile_complete,
};
use chat::queue::spawn_turn_completion_idle_queue_listener;
use chat::session_runtime::{
    auto_restore_session, provider_handles_channel, resolve_thread_parent,
};
use chat::settings::direct_role_binding;
use chat::settings::{check_auth, check_owner, cleanup_old_uploads, load_bot_settings};
use chat::shared_state::{RuntimeHttpCache, RuntimePorts};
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
        provider_auth_profile, provider_hosting, resident_loops, session_backend,
        session_forwarding, session_host, settings, tmux_common, tui_input, tui_o,
        tui_prompt_dedupe, turn_host, turn_summary_line,
    };
}

#[path = "services/discord/a2ui/mod.rs"]
mod a2ui;
#[path = "services/discord/channel_reader.rs"]
pub mod channel_reader;
#[path = "services/discord/channels.rs"]
pub mod channels;
#[path = "services/discord/handoff.rs"]
pub mod handoff;
#[path = "services/discord/threads.rs"]
pub mod threads;

pub type BotClient = poise::serenity_prelude::Http;

#[path = "services/discord/commands.rs"]
pub mod commands;
#[path = "services/discord/inbound.rs"]
mod inbound;
#[path = "services/discord/model_picker_interaction.rs"]
mod model_picker_interaction;

#[path = "services/discord/receive.rs"]
pub mod receive;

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
    queue_reaction_failed: |channel, shared, message| {
        Box::pin(
            chat::outbound::reaction_control::ensure_queue_reaction_or_fallback_http(
                channel, shared, message, false,
            ),
        )
    },
    routine_owner: chat::routine_delivery::routine_owner,
    #[cfg(unix)]
    start_observing: chat::subagent_card::start_observing,
    #[cfg(unix)]
    observe: chat::subagent_card::observe,
    messenger: |_| chat::messenger::discord(inbound::thread_starter, inbound::original),
};

pub fn new_registry() -> status::HealthRegistry {
    chat::messenger::registry(RUNTIME_PORTS)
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
