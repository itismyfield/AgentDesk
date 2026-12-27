use poise::serenity_prelude::ChannelId;
use std::collections::HashSet;
#[cfg(any(test, feature = "test-support"))]
use std::sync::Mutex;
use std::sync::{LazyLock, OnceLock};

const ENABLE_ENV: &str = "AGENTDESK_E2E_CONTROL";
const CHANNELS_ENV: &str = "AGENTDESK_E2E_CHANNEL_IDS";
static BOOT: LazyLock<BootConfig> = LazyLock::new(BootConfig::default);
#[cfg(any(test, feature = "test-support"))]
static TEST_CONTROL: Mutex<Option<TestControl>> = Mutex::new(None);
#[cfg(any(test, feature = "test-support"))]
struct TestControl {
    enabled: bool,
    channels: HashSet<u64>,
}

#[cfg(any(test, feature = "test-support"))]
fn test_control() -> std::sync::MutexGuard<'static, Option<TestControl>> {
    TEST_CONTROL.lock().unwrap_or_else(|e| e.into_inner())
}

fn enabled_from_env() -> bool {
    crate::utils::env_flag(ENABLE_ENV, false)
}

fn allowed_channels_from_env() -> HashSet<u64> {
    std::env::var(CHANNELS_ENV)
        .unwrap_or_default()
        .split(',')
        .filter_map(|value| value.trim().parse::<u64>().ok())
        .filter(|channel_id| *channel_id > 0)
        .collect()
}

#[derive(Default)]
pub struct BootConfig {
    enabled: OnceLock<bool>,
    channels: OnceLock<HashSet<u64>>,
}

impl BootConfig {
    pub fn enabled(&self, read: impl FnOnce() -> bool) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(control) = test_control().as_ref() {
            return control.enabled;
        }
        *self.enabled.get_or_init(read)
    }

    pub fn channel_is_allowed(
        &self,
        channel_id: u64,
        read_enabled: impl FnOnce() -> bool,
        read_ids: impl FnOnce() -> HashSet<u64>,
    ) -> bool {
        self.enabled(read_enabled) && self.contains(channel_id, read_ids)
    }

    fn contains(&self, channel_id: u64, read_ids: impl FnOnce() -> HashSet<u64>) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(control) = test_control().as_ref() {
            return control.channels.contains(&channel_id);
        }
        self.channels.get_or_init(read_ids).contains(&channel_id)
    }
}

pub fn enabled() -> bool {
    BOOT.enabled(enabled_from_env)
}

pub fn is_e2e_channel(channel: ChannelId) -> bool {
    BOOT.contains(channel.get(), allowed_channels_from_env)
}

pub fn channel_is_allowed(channel_id: u64) -> bool {
    BOOT.channel_is_allowed(channel_id, enabled_from_env, allowed_channels_from_env)
}

#[cfg(any(test, feature = "test-support"))]
pub struct TestControlGuard(Option<TestControl>);

#[cfg(any(test, feature = "test-support"))]
impl TestControlGuard {
    pub fn set(enabled: bool, channel_ids: impl IntoIterator<Item = u64>) -> Self {
        Self(test_control().replace(TestControl {
            enabled,
            channels: channel_ids.into_iter().collect(),
        }))
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for TestControlGuard {
    fn drop(&mut self) {
        *test_control() = self.0.take();
    }
}
