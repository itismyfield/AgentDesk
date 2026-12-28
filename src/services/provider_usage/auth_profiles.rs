use super::policy::{DEFAULT_DANGER_PCT, live_setting, stale_sec};
use super::pressure::account_key;
use super::snapshots::with_pressure;
use crate::services::settings;

pub(crate) fn profile_deferred(
    provider: &crate::domain::provider::ProviderKind,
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

pub(crate) fn least_used<'a>(provider: &str, profiles: &'a [String]) -> Option<&'a str> {
    let now = chrono::Utc::now().timestamp();
    let stale = stale_sec();
    with_pressure(|map| {
        profiles
            .iter()
            .filter_map(|id| {
                let used = map
                    .get(&account_key(provider, id))?
                    .utilization(stale, now)?;
                Some((id.as_str(), used))
            })
            .min_by_key(|(_, used)| *used)
            .map(|(id, _)| id)
    })
}
