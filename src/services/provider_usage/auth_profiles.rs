use super::policy::{DEFAULT_DANGER_PCT, live_setting, stale_sec};
use super::pressure::account_key;
use super::snapshots::with_pressure;
use crate::services::settings;

pub(crate) fn profile_deferred(
    provider: &crate::services::provider::ProviderKind,
    profile: &str,
) -> bool {
    let danger = if live_setting(&settings::DISPATCH_GATE_ENABLED, None).value {
        live_setting(&settings::DISPATCH_GATE_DANGER_PCT, None).value
    } else {
        DEFAULT_DANGER_PCT
    };
    let now = chrono::Utc::now().timestamp();
    profile_reset(provider.as_str(), profile, danger, now).is_some()
}

pub fn profile_reset(provider: &str, profile: &str, danger: u64, now: i64) -> Option<i64> {
    let key = account_key(provider, profile);
    with_pressure(|map| map.get(&key)?.reset(danger, stale_sec(), now))
}
