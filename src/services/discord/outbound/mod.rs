//! Discord outbound delivery domain (#1006).
//!

use std::sync::OnceLock;
pub mod bot_http;

pub mod completed_turn_ledger; // #4564
pub mod confirmation;
pub mod delivery;
pub use adk_runtime::services::discord::outbound::image_format;
#[cfg(test)]
mod image_format_tests;
pub(crate) mod manual_delivery;
pub mod message;
pub mod o_writer_io;
#[cfg(test)]
mod outbound_delivery_port_tests;
pub(crate) mod policy;
pub mod raw_output;
pub mod reaction_control;
pub mod restart_report_types;
pub mod send_api;
pub mod send_gate;
pub mod send_target;
pub mod send_to_agent;
pub mod serenity_reference;
pub use serenity_reference::recovery_notice;
mod transport;

pub use crate::domain::outbound::policy::DISCORD_MESSAGE_HARD_LIMIT_CHARS as DISCORD_HARD_LIMIT_CHARS;
pub use crate::domain::outbound::port::DiscordOutboundClient;
pub use crate::domain::outbound::result::DeliveryResult;
pub use message::DiscordOutboundMessage;
pub use policy::DiscordOutboundPolicy;
pub use transport::{
    HttpOutboundClient, OutboundDedupClaim, OutboundDedupReservation, OutboundDedupWait,
    OutboundDeduper, outbound_fingerprint,
};
pub(super) use transport::{SerenityOutboundClient, outbound_full_fingerprint, parse_message_id};

/// Process-wide in-memory outbound deduper shared by every Discord producer.
///
/// This is the last guard around actual Discord sends. Durable SQL outbox
/// uniqueness still belongs to the `message_outbox` enqueue/claim pipeline;
/// this helper only suppresses duplicate sends once a producer has built an
/// outbound delivery key in-process.
pub fn shared_outbound_deduper() -> &'static OutboundDeduper {
    static DEDUPER: OnceLock<OutboundDeduper> = OnceLock::new();
    DEDUPER.get_or_init(OutboundDeduper::new)
}

/// Installs the ports engine producers use to reach Discord outbound, before any command runs.
pub fn install_engine_ports() {
    adk_runtime::services::discord_http::install(
        transport::engine_http_deliver,
        transport::ENGINE_HTTP_EDIT,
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
