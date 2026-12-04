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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_non_gateway_role_leaves_writer_channels_to_the_gateway() {
        use crate::services::tui_o::cutover::test_override;
        use RuntimeHandoffKind::{ClaudeTui, CodexTui};
        let _o = test_override::force_channels(&[(1, ClaudeTui), (2, ClaudeTui), (3, CodexTui)]);
        test_override::with_channels(|boot| {
            let count = |provider, role| gateway_only_channels(provider, role, boot);
            assert_eq!(count("claude", HostRole::Runner), Some(2));
            assert_eq!(count("Codex", HostRole::Standby), Some(1));
            assert_eq!(count("claude", HostRole::Gateway), Some(0));
            assert_eq!(count("gemini", HostRole::Runner), Some(0));
        });
        // A recorded thread child is one more writer a non-gateway role leaves to the gateway.
        #[cfg(unix)]
        {
            let child = serde_json::from_value(serde_json::json!({
                "channel":9,"policy_parent":1,"sources":[],"initial_anchor":0,
                "build_digest":"fixture","at":"2026-11-12T00:00:00Z"
            }))
            .unwrap();
            test_override::with_channels(|boot| {
                boot.unwrap().record_child_fixture(&child);
                assert_eq!(
                    gateway_only_channels("claude", HostRole::Runner, boot),
                    Some(3)
                );
                assert_eq!(
                    gateway_only_channels("codex", HostRole::Runner, boot),
                    Some(1)
                );
            });
        }
        // An unknown list is not an empty one: health must keep the reason without evidence.
        assert_eq!(
            gateway_only_channels("claude", HostRole::Runner, None),
            None
        );
    }
}
