//! Gateway and PG execution-owner roles for TUI intake and output.

use super::channel_policy::BootChannels;
use crate::services::agent_protocol::RuntimeHandoffKind;

/// Degraded reason a non-gateway node carries for each provider whose writer channels only the
/// gateway may serve.
pub const TUI_OUTPUT_REQUIRES_GATEWAY: &str = "tui_output_requires_gateway";

/// How this process holds the Discord gateway for one provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostRole {
    Gateway,
    Runner,
    Standby,
}

/// How many of `provider`'s boot writer channels this node leaves to the gateway; `None` when
/// the boot list is unknown, which health must not read as zero.
pub fn gateway_only_channels(
    provider: &str,
    role: HostRole,
    boot: Option<&BootChannels>,
) -> Option<usize> {
    gateway_only_channel_ids(provider, role, boot).map(|channels| channels.len())
}

/// The writer channels this role leaves to the gateway, with the same unknown-list semantics.
pub fn gateway_only_channel_ids(
    provider: &str,
    role: HostRole,
    boot: Option<&BootChannels>,
) -> Option<Vec<u64>> {
    let kind = match provider.trim().to_ascii_lowercase().as_str() {
        "claude" => RuntimeHandoffKind::ClaudeTui,
        "codex" => RuntimeHandoffKind::CodexTui,
        _ => return Some(Vec::new()),
    };
    if role == HostRole::Gateway {
        return Some(Vec::new());
    }
    let boot = boot?;
    let channels = boot.output_channels();
    let owned = channels
        .into_iter()
        .filter(|id| boot.kind(*id) == Some(kind))
        .filter(|id| {
            !boot.execution(*id).is_some_and(|view| {
                view.permit.is_ok_and(|permit| {
                    matches!(
                        permit.gate().current(),
                        super::ownership::GatewayOwnership::ExecutionOwned { .. }
                    )
                })
            })
        });
    Some(owned.collect())
}
