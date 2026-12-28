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

pub(crate) fn launch_choice<'a>(
    provider: &'a crate::domain::provider::ProviderKind,
    candidates: &'a [String],
    project: Option<&'a (u64, Option<String>)>,
    valid: impl Fn(&str) -> bool + 'a,
) -> impl FnOnce(Option<&str>) -> Option<String> + 'a {
    let available = move |id: &str| !profile_deferred(provider, id) && valid(id);
    let eligible = project.map(|_| {
        candidates
            .iter()
            .filter(|id| available(id))
            .collect::<Vec<_>>()
    });
    move |prior: Option<&str>| {
        let Some(eligible) = eligible else {
            return prior
                .filter(|id| available(id))
                .map(str::to_owned)
                .or_else(|| candidates.iter().find(|id| available(id)).cloned());
        };
        let recorded = project.and_then(|(_, profile)| profile.as_deref());
        let held = recorded.or(prior);
        if let Some(id) = eligible.iter().find(|id| Some(id.as_str()) == held) {
            return Some(id.to_string());
        }
        let now = chrono::Utc::now().timestamp();
        let stale = stale_sec();
        let best = with_pressure(|map| {
            eligible
                .iter()
                .copied()
                .filter_map(|id| {
                    let used = map
                        .get(&account_key(provider.as_str(), id))?
                        .utilization(stale, now)?;
                    Some((id, used))
                })
                .min_by_key(|(_, used)| *used)
                .map(|(id, _)| id)
        });
        best.or_else(|| {
            tracing::info!(
                provider = provider.as_str(),
                "project quota unavailable, using configured profile order"
            );
            eligible.first().copied()
        })
        .cloned()
    }
}
