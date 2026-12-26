use super::channel_policy::BootChannels;
use crate::services::agent_protocol::RuntimeHandoffKind;

pub const TUI_OUTPUT_REQUIRES_GATEWAY: &str = "tui_output_requires_gateway";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostRole {
    Gateway,
    Runner,
    Standby,
}

pub fn gateway_only_channels(
    provider: &str,
    role: HostRole,
    boot: Option<&BootChannels>,
) -> Option<usize> {
    gateway_only_channel_ids(provider, role, boot).map(|channels| channels.len())
}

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
