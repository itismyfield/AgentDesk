use std::sync::OnceLock;
pub mod bot_http;
pub mod channel;

#[path = "../answer_port.rs"]
pub mod answer_port;
#[path = "../../chat/finish/done_ledger.rs"]
pub mod completed_turn_ledger;
pub mod confirmation;
pub mod delivery;
#[cfg(test)]
#[path = "../../image_format_tests.rs"]
mod image_format_tests;
pub(crate) mod manual_delivery;
pub mod message;
#[cfg(test)]
mod outbound_delivery_port_tests;
pub(crate) mod policy;
pub mod ports;
mod raw_message;
pub mod raw_output;
pub mod reaction_control;
#[path = "../answer_port/repost.rs"]
pub mod repost;
pub mod rest;
#[path = "../../chat/recovery/restart_report_types.rs"]
pub mod restart_report_types;
pub mod send_api;
pub mod send_gate;
pub mod send_target;
pub mod send_to_agent;
pub mod serenity_reference;
#[cfg(any(test, feature = "test-support"))]
#[path = "../../chat/state/parts_rest_hook_test_support.rs"]
pub mod test_rest;
pub use serenity_reference::recovery_notice;
mod transport;

pub use crate::domain::outbound::key::{outbound_fingerprint, outbound_full_fingerprint};
pub use crate::domain::outbound::policy::DISCORD_MESSAGE_HARD_LIMIT_CHARS as DISCORD_HARD_LIMIT_CHARS;
pub use crate::domain::outbound::result::DeliveryResult;
pub use message::DiscordOutboundMessage;
pub use policy::DiscordOutboundPolicy;
pub(super) use transport::{DiscordOutboundClient, SerenityOutboundClient};
pub use transport::{
    HttpOutboundClient, OutboundDedupClaim, OutboundDedupReservation, OutboundDeduper,
};

pub fn shared_outbound_deduper() -> &'static OutboundDeduper {
    static DEDUPER: OnceLock<OutboundDeduper> = OnceLock::new();
    DEDUPER.get_or_init(OutboundDeduper::new)
}

pub fn install_engine_ports() {
    adk_runtime::services::discord_http::install(
        transport::engine_http_deliver,
        transport::ENGINE_HTTP_EDIT,
        rest::guild_channel_access,
    );
}

pub fn delivery_record_rollout_health_json() -> serde_json::Value {
    serde_json::json!({
        "shadow_enabled": false,
        "authority_enabled": true,
        "mode": "authority_only",
        "dedup_authority": "durable_delivery_record_frontier",
        "same_turn_backward_write_enforcement": "enforcing",
        "flag_source": {
            "shadow": "compiled_default",
            "authority": "compiled_default",
        },
        "warning_count": 0,
        "configuration_warnings": [],
    })
}

pub mod registry {
    use super::bot_http::{BotHandles, clients};
    use super::channel::turn_io;
    use crate::services::chat::status::{HealthRegistry, reply_bots};
    use std::sync::Arc;
    pub fn new_registry() -> HealthRegistry {
        use super::send_gate::{ManualOutboundOptions, send_manual_message};
        use crate::services::chat::{catch_up::RUNTIME_PORTS, shared_state::RegistryPorts};
        use crate::services::message_outbox::source_registry::SendCallerClass;
        HealthRegistry::with_ports(RegistryPorts {
            clients: Box::new(Arc::new(BotHandles::default())),
            runtime: RUNTIME_PORTS,
            init: |r| reply_bots::init_utility_bots(clients(r)),
            reply: |r, c| reply_bots::init_reply_bots(clients(r), c),
            identity: |r, role| Box::pin(clients(r).utility_bot_user_id_resolution(role)),
            routine: |r, bot| Box::pin(clients(r).routine_bot(bot)),
            edit_delegation: |r, origin, worker, details| {
                Box::pin(crate::services::chat::delegation_card::edit(
                    r, origin, worker, details,
                ))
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
            delete: |r, bot, c, m| {
                Box::pin(async move {
                    let http = clients(r)
                        .resolve_bot_http(bot)
                        .await
                        .map_err(|(_, body)| body)?;
                    super::transport::SerenityOutboundClient::unpaced(http)
                        .remove(c, m)
                        .await
                        .map_err(|error| error.to_string())
                })
            },
            handoff: |r, pool, text, id, actor, visible| {
                let post = super::manual_delivery::HandoffPost::new(pool, id, text.1, visible);
                Box::pin(send_manual_message(
                    r,
                    Some(pool),
                    text,
                    (None, id),
                    ManualOutboundOptions {
                        command_audit_actor: Some(actor),
                        handoff: Some(post),
                        ..Default::default()
                    },
                    SendCallerClass::LoopbackInternal,
                ))
            },
        })
    }
}
