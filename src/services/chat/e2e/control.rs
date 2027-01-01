#[cfg(any(test, feature = "test-support"))]
pub use super::e2e_channels::{BootConfig, TestControlGuard};
pub use super::e2e_channels::{channel_is_allowed, enabled, is_e2e_channel};
use crate::domain::ids::{ChannelId, MessageId};

use super::status::HealthRegistry;
use crate::domain::provider::ProviderKind;

pub async fn delete_message(
    registry: &HealthRegistry,
    provider: &ProviderKind,
    channel_id: ChannelId,
    message_id: MessageId,
) -> Result<(), String> {
    if !channel_is_allowed(channel_id.get()) {
        return Err("channel is not in AGENTDESK_E2E_CHANNEL_IDS".to_string());
    }
    ((registry.bots.messenger)(channel_id).delete)(
        registry,
        provider.as_str(),
        channel_id,
        message_id,
    )
    .await
}

#[cfg(test)]
#[path = "control/tests"]
mod tests {
    use super::*;

    use std::collections::HashSet;

    #[test]
    fn allowlist_rejects_unconfigured_channels() {
        use std::cell::Cell;

        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let config = BootConfig::default();
        let inputs = Cell::new((true, 44));
        let enabled_reads = Cell::new(0);
        let channel_reads = Cell::new(0);
        let read_enabled = || {
            enabled_reads.set(enabled_reads.get() + 1);
            inputs.get().0
        };
        let read_channels = || {
            channel_reads.set(channel_reads.get() + 1);
            HashSet::from([inputs.get().1])
        };
        let allowed = |id| config.channel_is_allowed(id, read_enabled, read_channels);

        assert!(config.enabled(read_enabled));
        assert_eq!(channel_reads.get(), 0);
        assert!(allowed(44));
        inputs.set((false, 45));
        assert!(allowed(44));
        assert!(!allowed(45));
        assert!(!BootConfig::default().channel_is_allowed(45, || false, read_channels));
        assert_eq!((enabled_reads.get(), channel_reads.get()), (1, 1));

        let _control = TestControlGuard::set(true, [44]);
        assert!(channel_is_allowed(44));
        assert!(!channel_is_allowed(45));
    }
}
