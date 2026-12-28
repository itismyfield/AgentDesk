use std::sync::OnceLock;
pub mod bot_http;
pub mod channel;

pub mod completed_turn_ledger;
pub mod confirmation;
pub mod delivery;
pub use adk_runtime::services::discord::outbound::image_format;
#[cfg(test)]
mod image_format_tests;
pub(crate) mod manual_delivery;
pub mod message;
pub mod o_writer_io;
pub mod o_writer_repost_io;
#[cfg(test)]
mod outbound_delivery_port_tests;
pub(crate) mod policy;
pub mod ports;
mod raw_message;
pub mod raw_output;
pub mod reaction_control;
pub mod rest;
pub mod restart_report_types;
pub mod send_api;
pub mod send_gate;
pub mod send_target;
pub mod send_to_agent;
pub mod serenity_reference;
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
