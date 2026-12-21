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
    with_pressure(|map| {
        map.get(&account_key(provider.as_str(), profile))
            .is_some_and(|snapshot| {
                snapshot.defers(danger, stale_sec(), chrono::Utc::now().timestamp())
            })
    })
}
