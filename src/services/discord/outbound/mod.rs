//! Discord outbound delivery domain (#1006).
//!
//! This directory module hosts the v3 outbound envelope, policy, planner,
//! delivery implementation, result type, and shared transport/dedup
//! primitives.

use std::sync::OnceLock;
pub mod body_census;
pub mod bot_http;

pub mod completed_turn_ledger; // #4564
pub mod confirmation;
pub mod decision;
pub mod delivery;
pub(in crate::services::discord) mod delivery_frontier_probe;
pub mod delivery_record; // #3089 B0
pub use adk_runtime::services::discord::outbound::image_format;
#[cfg(test)]
mod image_format_tests;
pub(crate) mod manual_delivery;
pub mod message;
pub use adk_runtime::services::discord::outbound::notification_policy;
#[cfg(unix)]
pub mod o_delivery_evidence;
#[cfg(unix)]
pub(in crate::services::discord) mod o_delivery_manifest;
pub mod o_writer_io;
pub mod o_writer_legacy;
#[cfg(test)]
mod outbound_delivery_port_tests;
pub(crate) mod policy;
pub mod reaction_control;
// Read-only projection over `delivery_record`'s evidence, without verdict authority.
// Unix-gated because its reader, `health::reachability::composite`, is unix-only.
pub mod raw_output;
#[cfg(unix)]
pub mod receipt_index;
pub mod restart_report_types;
pub(crate) mod result;
pub mod send_api;
pub mod send_gate;
pub mod send_target;
pub mod send_to_agent;
pub mod serenity_reference;
pub use serenity_reference::recovery_notice;
mod transport;
pub mod turn_output_controller; // #3089 A1

pub use crate::domain::outbound::port::DiscordOutboundClient;
pub use crate::domain::outbound::result::{DeliveryResult, DiscordTransportReceipt};
pub use decision::{
    DISCORD_MESSAGE_HARD_LIMIT_CHARS as DISCORD_HARD_LIMIT_CHARS,
    DISCORD_MESSAGE_SAFE_CHARS as DISCORD_SAFE_LIMIT_CHARS,
};
pub use message::DiscordOutboundMessage;
pub use policy::DiscordOutboundPolicy;
pub use transport::{
    HttpOutboundClient, OutboundDedupClaim, OutboundDedupReservation, OutboundDedupWait,
    OutboundDeduper, outbound_fingerprint, post_serenity_message_with_nonce,
};
pub(super) use transport::{outbound_full_fingerprint, parse_channel_id};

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
    delivery_record::delivery_record_rollout_health_json()
}
