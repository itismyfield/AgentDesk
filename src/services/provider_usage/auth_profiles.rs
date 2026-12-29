use super::policy::{DEFAULT_DANGER_PCT, live_setting, stale_sec};
use super::pressure::account_key;
use super::snapshots::with_pressure;
use crate::domain::provider::ProviderKind;
use crate::services::cswap::{ClaudeAccountsResponse, ProjectWait};
use crate::services::provider_auth_profile::{
    ProviderAuthOverlay, overlay_for_home, validate_instance_overlay,
};
use crate::services::settings;

pub(crate) fn project_choice<'a>(
    accounts: &ClaudeAccountsResponse,
    candidates: impl Iterator<Item = (&'a str, &'a str)>,
    stage: Option<(bool, Option<u64>)>,
) -> Result<ProviderAuthOverlay, ProjectWait> {
    use ProjectWait::{Limit, Unavailable};
    let (makes, danger) = stage.unwrap_or_else(|| (false, Some(launch_danger())));
    let danger = danger.ok_or(Unavailable)?;
    let now = chrono::Utc::now().timestamp();
    let stale = stale_sec();
    let line = super::policy::work_line();
    let evaluate = |(id, alias): (&str, &str)| {
        let (home, fetched_at, buckets) = accounts.project_usage(alias)?;
        let data =
            serde_json::json!({"provider":"claude","fetched_at":fetched_at,"buckets":buckets});
        let (_, quota) =
            super::pressure::snapshot_from_provider_payload(&data).ok_or(Unavailable)?;
        let latest = with_pressure(|map| {
            map.get(&account_key("claude", id))
                .filter(|q| q.fetched_at > fetched_at)
                .cloned()
        });
        let quota = latest.unwrap_or(quota);
        let used = quota.utilization(stale, now).ok_or(Unavailable)?;
        let work = makes
            .then(|| quota.work_reset(line.pct, line.free_sec, stale, now))
            .flatten();
        if let Some(until) = quota.reset(danger, stale, now).max(work) {
            return Err(Limit(until));
        }
        let mut overlay = overlay_for_home(ProviderKind::Claude, id, &home);
        overlay.cswap_account = Some(alias.to_owned());
        validate_instance_overlay(&overlay).map_err(|_| Unavailable)?;
        Ok((used, overlay))
    };
    candidates
        .map(evaluate)
        .min_by_key(|result| match result {
            Ok((used, _)) => (0, *used as i64),
            Err(Limit(until)) => (1, *until),
            Err(_) => (2, 0),
        })
        .unwrap_or(Err(Unavailable))
        .map(|(_, overlay)| overlay)
}

pub(crate) fn profile_deferred(provider: &ProviderKind, profile: &str) -> bool {
    let danger = launch_danger();
    let now = chrono::Utc::now().timestamp();
    profile_reset(provider.as_str(), profile, danger, now).is_some()
}

fn launch_danger() -> u64 {
    if live_setting(&settings::DISPATCH_GATE_ENABLED, None).value {
        live_setting(&settings::DISPATCH_GATE_DANGER_PCT, None).value
    } else {
        DEFAULT_DANGER_PCT
    }
}

pub fn profile_reset(provider: &str, profile: &str, danger: u64, now: i64) -> Option<i64> {
    let key = account_key(provider, profile);
    with_pressure(|map| map.get(&key)?.reset(danger, stale_sec(), now))
}

pub(crate) fn configured(
    candidates: &[String],
    prior: Option<&str>,
    available: impl Fn(&str) -> bool,
) -> Option<String> {
    prior
        .filter(|id| candidates.iter().any(|c| c == id) && available(id))
        .map(str::to_owned)
        .or_else(|| candidates.iter().find(|id| available(id)).cloned())
}

pub(crate) fn launch_choice<'a>(
    provider: &'a ProviderKind,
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
            return configured(candidates, prior, available);
        };
        let held = project
            .and_then(|(_, profile)| profile.as_deref())
            .or(prior);
        let now = chrono::Utc::now().timestamp();
        let stale = stale_sec();
        with_pressure(|map| {
            let rank = |id: &&String| {
                let pressure = map.get(&account_key(provider.as_str(), id));
                let used = pressure.and_then(|p| p.utilization(stale, now));
                (Some(id.as_str()) != held, used.unwrap_or(u64::MAX))
            };
            eligible.into_iter().min_by_key(rank).cloned()
        })
    }
}
