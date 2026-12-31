use std::collections::BTreeMap;
use std::sync::{LazyLock, RwLock};

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::Model;

use crate::services::cswap::{
    AccountRead, ClaudeAccountsResponse, ClaudeAccountsStatus, CswapService,
};
use crate::services::provider_auth_profile::ProviderAuthOverlay;

const MAX_AGE_SECONDS: i64 = 15 * 60;
const STATUSLINE_SETTLE: chrono::Duration = chrono::Duration::seconds(60);

pub mod antigravity;
mod statusline;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Quota {
    five_hour: Option<Window>,
    seven_day: Option<Window>,
    fable_seven_day: Option<Window>,
    codex_blocked_until: Option<DateTime<Utc>>,
    as_of: DateTime<Utc>,
}

#[derive(Clone, Copy)]
pub enum Selected {
    Before(DateTime<Utc>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Window {
    percent: u8,
    exhausted: bool,
    reset: DateTime<Utc>,
}

impl Window {
    fn new(percent: f64, reset: DateTime<Utc>, now: DateTime<Utc>) -> Option<Self> {
        ((0.0..=100.0).contains(&percent) && reset > now).then_some(Self {
            percent: percent.round() as u8,
            exhausted: percent == 100.0,
            reset,
        })
    }
}

impl Quota {
    const LABELS: [&'static str; 3] = ["5h", "7d", "Fable 7d"];

    pub(crate) fn line_range(payload: &str) -> Option<std::ops::Range<usize>> {
        let (header, tail) = payload.split_once('\n')?;
        let line = tail.lines().next()?;
        let usage = line.strip_prefix("-# ")?;
        Self::LABELS
            .into_iter()
            .any(|label| {
                usage
                    .strip_prefix(label)
                    .is_some_and(|rest| rest.starts_with(' '))
            })
            .then_some(header.len()..header.len() + 1 + line.len())
    }

    pub(crate) fn limit_reset(self) -> Option<DateTime<Utc>> {
        [self.five_hour, self.seven_day, self.fable_seven_day]
            .into_iter()
            .flatten()
            .max_by_key(|window| (window.exhausted, window.percent, window.reset))
            .map(|window| window.reset)
    }

    pub(super) fn append(self, line: &mut String) {
        let [five, seven, fable] = Self::LABELS;
        let windows = [
            (five, self.five_hour, "%H:%M"),
            (seven, self.seven_day, "%m/%d %H:%M"),
            (fable, self.fable_seven_day, "%m/%d %H:%M"),
        ]
        .into_iter()
        .filter_map(|(label, window, format)| Some((label, window?, format)))
        .collect::<Vec<_>>();
        let minute = |window: &Window| window.reset.timestamp().div_euclid(60);
        for (index, (label, window, format)) in windows.iter().enumerate() {
            line.push_str(if index == 0 { "\n-# " } else { " · " });
            line.push_str(&format!("{label} {}%", window.percent));
            if windows
                .get(index + 1)
                .is_some_and(|(_, next, _)| minute(next) == minute(window))
            {
                continue;
            }
            let left = (window.reset - self.as_of).num_minutes();
            let left = if left >= 24 * 60 {
                format!("{}d {}h", left / (24 * 60), left % (24 * 60) / 60)
            } else {
                format!("{}h {}m", left / 60, left % 60)
            };
            let reset = window.reset.with_timezone(&chrono_tz::Asia::Seoul);
            line.push_str(&format!(" ({left}, {})", reset.format(format)));
        }
    }

    pub(crate) fn from_claude_status(params: &Value, now: DateTime<Utc>) -> Option<Self> {
        let pools = params["pools"].as_array()?;
        if pools.is_empty() {
            return Some(Self::default());
        }
        let window = |pool_id: &str, meter_id: &str| {
            pools
                .iter()
                .filter(|pool| pool["poolId"] == pool_id)
                .filter_map(|pool| pool["meters"].as_array())
                .flatten()
                .filter(|meter| meter["meterId"] == meter_id)
                .find_map(|meter| {
                    Window::new(
                        meter["usedPercent"].as_f64()?,
                        DateTime::parse_from_rfc3339(meter["resetsAt"].as_str()?)
                            .ok()?
                            .to_utc(),
                        now,
                    )
                })
        };
        Self {
            five_hour: window("plan", "five_hour"),
            seven_day: window("plan", "seven_day"),
            fable_seven_day: window("seven_day_fable", "seven_day"),
            ..Self::default()
        }
        .current(now)
    }

    pub(crate) fn current(mut self, now: DateTime<Utc>) -> Option<Self> {
        self.five_hour = self.five_hour.filter(|window| window.reset > now);
        self.seven_day = self.seven_day.filter(|window| window.reset > now);
        self.fable_seven_day = self.fable_seven_day.filter(|window| window.reset > now);
        self.as_of = now;
        self.codex_blocked_until = self.codex_blocked_until.filter(|reset| *reset > now);
        (self.five_hour.is_some()
            || self.seven_day.is_some()
            || self.fable_seven_day.is_some()
            || self.codex_blocked_until.is_some())
        .then_some(self)
    }
}

fn fresh(fetched: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    let age = now.signed_duration_since(fetched);
    (chrono::Duration::zero()..=chrono::Duration::seconds(MAX_AGE_SECONDS)).contains(&age)
}

fn claude(response: &ClaudeAccountsResponse, now: DateTime<Utc>) -> Option<Quota> {
    if !fresh(response.fetched_at, now)
        || response.status != ClaudeAccountsStatus::Ok
        || response.usage_data_stale
    {
        return None;
    }
    let number = response.active_account_number?;
    let mut active = response.accounts.iter().filter(|account| account.active);
    let account = active.next()?;
    if active.next().is_some()
        || account.number != Some(number)
        || account.usage_status.as_deref() != Some("ok")
    {
        return None;
    }
    if let Some(fetched) = &account.usage_fetched_at {
        if !fresh(fetched.parse().ok()?, now) {
            return None;
        }
    } else {
        let base_age = account.usage_age_seconds?;
        if !base_age.is_finite() || base_age < 0.0 {
            return None;
        }
        let age = base_age
            + now
                .signed_duration_since(response.fetched_at)
                .num_milliseconds() as f64
                / 1000.0;
        if !(0.0..=MAX_AGE_SECONDS as f64).contains(&age) {
            return None;
        }
    }
    let usage = account.usage.as_ref()?;
    let window = |value: &crate::services::cswap::ClaudeAccountUsageWindow| {
        Window::new(value.pct?, value.resets_at.as_ref()?.parse().ok()?, now)
    };
    Quota {
        five_hour: usage.five_hour.as_ref().and_then(window),
        seven_day: usage.seven_day.as_ref().and_then(window),
        fable_seven_day: usage
            .extra
            .get("scoped")
            .and_then(Value::as_array)
            .and_then(|scoped| unique_window(scoped, "Fable"))
            .and_then(|window| {
                Window::new(
                    window["pct"].as_f64()?,
                    window["resetsAt"].as_str()?.parse().ok()?,
                    now,
                )
            }),
        codex_blocked_until: None,
        as_of: now,
    }
    .current(now)
}

fn unique_window<'a>(windows: &'a [Value], name: &str) -> Option<&'a Value> {
    let mut matching = windows.iter().filter(|window| window["name"] == name);
    let window = matching.next()?;
    matching.next().is_none().then_some(window)
}

#[derive(Clone, Copy)]
struct BucketUsage {
    percent: f64,
    reset: Option<DateTime<Utc>>,
}

impl BucketUsage {
    fn window(self, now: DateTime<Utc>) -> Option<Window> {
        Window::new(self.percent, self.reset?, now)
    }
}

fn bucket_usage(buckets: &[Value], name: &str) -> Option<BucketUsage> {
    let bucket = unique_window(buckets, name)?;
    let limit = bucket.get("limit")?.as_f64()?;
    let used = bucket.get("used")?.as_f64()?;
    if !limit.is_finite() || limit <= 0.0 || !(0.0..=limit).contains(&used) {
        return None;
    }
    Some(BucketUsage {
        percent: used * 100.0 / limit,
        reset: bucket["reset"]
            .as_i64()
            .filter(|&at| at > 0)
            .and_then(|at| DateTime::from_timestamp(at, 0)),
    })
}

fn bucket_window(buckets: &[Value], name: &str, now: DateTime<Utc>) -> Option<Window> {
    bucket_usage(buckets, name)?.window(now)
}

fn buckets(data: &str, now: DateTime<Utc>, claude: bool) -> Option<Quota> {
    let value: Value = serde_json::from_str(data).ok()?;
    let buckets = value.get("buckets")?.as_array()?;
    let window = |name: &str| bucket_window(buckets, name, now);
    let (five_hour, seven_day) = (window("5h"), window("7d"));
    let codex_blocked_until = (!claude)
        .then(|| {
            [five_hour, window("1d"), seven_day]
                .into_iter()
                .flatten()
                .filter_map(|window| window.exhausted.then_some(window.reset))
                .max()
        })
        .flatten();
    Quota {
        five_hour,
        seven_day,
        fable_seven_day: if claude { window("7d Fable") } else { None },
        codex_blocked_until,
        as_of: now,
    }
    .current(now)
}

#[derive(Default)]
struct Cache {
    quotas: BTreeMap<(String, String), (DateTime<Utc>, Quota)>,
    profiles: BTreeMap<(String, u64), Selection>,
    antigravity: Option<antigravity::Sample>,
}

struct Selection {
    at: DateTime<Utc>,
    profile: String,
    default_claude_account: Option<u64>,
    launched_account: Option<AccountRead>,
}

static CACHE: LazyLock<RwLock<Cache>> = LazyLock::new(RwLock::default);

pub async fn claude_account_changed(channel: u64) -> Option<bool> {
    let launched = CACHE
        .read()
        .ok()?
        .profiles
        .get(&("claude".into(), channel))?
        .launched_account
        .clone()?;
    Some(launched.await? != CswapService::global().active_account().await?)
}

pub fn profile_quota_provider(provider: &str) -> Option<&str> {
    matches!(provider, "codex" | "claude").then_some(provider)
}

pub fn record_launch(
    channel: Option<u64>,
    overlay: ProviderAuthOverlay,
) -> Result<ProviderAuthOverlay, String> {
    let now = Utc::now();
    let default_claude = overlay.provider.as_str() == "claude" && overlay.profile_id == "default";
    let default_claude_account = default_claude
        .then(|| CswapService::global().cached_accounts_for_summary())
        .flatten()
        .filter(|response| claude(response, now).is_some())
        .and_then(|response| response.active_account_number);
    let launched_account = channel
        .filter(|_| default_claude)
        .and_then(|_| CswapService::start_account_read());
    if let Some(channel) = channel
        && let Some(provider) = profile_quota_provider(overlay.provider.as_str())
        && let Ok(mut cache) = CACHE.write()
    {
        cache.profiles.insert(
            (provider.to_string(), channel),
            Selection {
                at: now,
                profile: overlay.profile_id.clone(),
                default_claude_account,
                launched_account,
            },
        );
    }
    Ok(overlay)
}

pub async fn publish_shared_profile_quotas(pg_pool: &sqlx::PgPool) -> Result<(), sqlx::Error> {
    let now = chrono::Utc::now().timestamp();
    let rows: Vec<(String, String, String, i64)> = sqlx::query_as(
        "SELECT provider, profile_id, data, fetched_at FROM rate_limit_cache_sources
         WHERE (provider = 'codex' AND source = 'direct')
            OR (provider = 'claude' AND available AND fetched_at BETWEEN $1 AND $2)
         ORDER BY fetched_at, source",
    )
    .bind(now - MAX_AGE_SECONDS)
    .bind(now)
    .fetch_all(pg_pool)
    .await?;
    for (provider, profile_id, data, fetched_at) in rows {
        publish(&provider, &profile_id, &data, fetched_at);
    }
    Ok(())
}

pub async fn restore_profile_quotas_on_startup(pg_pool: &sqlx::PgPool) {
    match tokio::time::timeout(
        std::time::Duration::from_secs(5),
        publish_shared_profile_quotas(pg_pool),
    )
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!("[rate-limit-sync] startup quota restore failed: {error}"),
        Err(error) => tracing::warn!("[rate-limit-sync] startup quota restore timed out: {error}"),
    }
}

pub fn publish(provider: &str, profile: &str, data: &str, fetched_at: i64) {
    let Some(provider) = profile_quota_provider(provider) else {
        return;
    };
    let Some(fetched) = DateTime::from_timestamp(fetched_at, 0) else {
        return;
    };
    let quota = buckets(data, fetched, provider == "claude");
    if let Ok(mut cache) = CACHE.write() {
        let key = (provider.to_string(), profile.to_string());
        if cache
            .quotas
            .get(&key)
            .is_some_and(|(held, _)| *held > fetched)
        {
            return;
        }
        if let Some(quota) = quota {
            cache.quotas.insert(key, (fetched, quota));
        } else {
            cache.quotas.remove(&key);
        }
    }
}

impl Selection {
    fn allows(&self, selection: Selected) -> bool {
        match selection {
            Selected::Before(started) => self.at <= started,
        }
    }
}

fn profile_quota(
    cache: &Cache,
    provider: &str,
    profile: &str,
    now: DateTime<Utc>,
) -> Option<Quota> {
    let key = (provider.to_string(), profile.to_string());
    let (fetched, quota) = cache.quotas.get(&key)?;
    fresh(*fetched, now).then_some(*quota)?.current(now)
}

pub(crate) fn verified_codex_quota(profile: &str, now: DateTime<Utc>) -> Option<Quota> {
    let cache = CACHE.try_read().ok()?;
    profile_quota(&cache, "codex", profile, now)
}

pub fn codex_exhausted_reset(
    profile: &str,
    observed: DateTime<Utc>,
    is_subscription: impl FnOnce(&str) -> bool,
) -> Option<DateTime<Utc>> {
    if !is_subscription(profile) {
        return None;
    }
    let cache = CACHE.try_read().ok()?;
    codex_cache_reset(&cache, profile, observed, Utc::now())
}

fn codex_cache_reset(
    cache: &Cache,
    profile: &str,
    observed: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let (fetched, _) = cache
        .quotas
        .get(&("codex".to_owned(), profile.to_owned()))?;
    if profile == "default" || !(fresh(*fetched, observed) || fresh(observed, *fetched)) {
        return None;
    }
    profile_quota(cache, "codex", profile, now)?
        .codex_blocked_until
        .filter(|reset| *reset > observed)
}

fn cached_codex(
    cache: &RwLock<Cache>,
    channel: u64,
    selection: Selected,
    now: DateTime<Utc>,
) -> Option<Quota> {
    let cache = cache.try_read().ok()?;
    let selected = cache.profiles.get(&("codex".to_string(), channel))?;
    if !selected.allows(selection) {
        return None;
    }
    profile_quota(&cache, "codex", &selected.profile, now)
}

pub(crate) fn claude_footer(
    channel: u64,
    selection: Option<Selected>,
    profile: Option<&str>,
    session: Option<Quota>,
    now: DateTime<Utc>,
) -> Option<Quota> {
    let account = profile.and_then(|id| cached_claude(channel, selection, id, session, now));
    merge_claude(session, account)
}

fn cached_claude(
    channel: u64,
    selection: Option<Selected>,
    profile: &str,
    session: Option<Quota>,
    now: DateTime<Utc>,
) -> Option<Quota> {
    let cache = CACHE.try_read().ok()?;
    if profile != "default" {
        return profile_quota(&cache, "claude", profile, now);
    }
    let witnessed = profile_quota(&cache, "claude", "default", now)
        .filter(|account| same_account(session, account));
    let account = cache
        .profiles
        .get(&("claude".to_string(), channel))
        .filter(|selected| {
            selected.profile == profile
                && selection.is_some_and(|selection| selected.allows(selection))
        })
        .and_then(|selected| selected.default_claude_account);
    drop(cache);
    account
        .and_then(|account| {
            let response = CswapService::global().cached_accounts_for_summary()?;
            (response.active_account_number == Some(account)).then(|| claude(&response, now))?
        })
        .or(witnessed)
}

fn same_account(session: Option<Quota>, account: &Quota) -> bool {
    session
        .and_then(|session| session.seven_day)
        .zip(account.seven_day)
        .is_some_and(|(session, account)| (session.reset - account.reset).num_seconds().abs() <= 60)
}

fn merge_claude(session: Option<Quota>, account: Option<Quota>) -> Option<Quota> {
    let Some(mut session) = session else {
        return account;
    };
    session.five_hour = session
        .five_hour
        .or(account.and_then(|quota| quota.five_hour));
    session.seven_day = session
        .seven_day
        .or(account.and_then(|quota| quota.seven_day));
    session.fable_seven_day = account.and_then(|quota| quota.fable_seven_day);
    session.current(session.as_of)
}

pub struct Snapshot {
    pub quota: Option<Quota>,
    statusline: Option<statusline::Record>,
}

pub(crate) fn claude_effort(raw: &str) -> Option<&str> {
    super::effort_name(raw).map(|level| if level == "ultracode" { "ultra" } else { level })
}

impl Snapshot {
    pub(crate) fn model_between<'a>(
        &'a self,
        turn: Option<(DateTime<Utc>, DateTime<Utc>)>,
        mut model: Model<'a>,
    ) -> Model<'a> {
        if let Some((record, (start, end))) = self.statusline.as_ref().zip(turn)
            && (start..=end + STATUSLINE_SETTLE).contains(&record.observed_at())
            && model
                .name
                .is_none_or(|name| record.model_id() == Some(name))
        {
            model.name = model.name.or_else(|| record.model_id());
            model.effort = model.effort.or_else(|| record.effort());
            model.fast = record.fast();
            model.ultracode_requested = record.ultracode_requested();
        }
        model
    }
}

pub fn snapshot(
    provider: &str,
    channel: u64,
    selection: Option<Selected>,
    session_id: Option<&str>,
    logical_session: Option<&str>,
    show_quota: bool,
) -> Snapshot {
    let now = Utc::now();
    let statusline = if provider == "claude" {
        session_id.and_then(|session| {
            statusline::read(
                &crate::services::claude_tui::hook_bundle::statusline::record_dir(),
                session,
                now,
            )
        })
    } else {
        None
    };
    let quota = if show_quota {
        match provider {
            "claude" => {
                let own = statusline.as_ref().and_then(|record| record.quota(now));
                let profile = session_id
                    .zip(logical_session)
                    .and_then(|(session, logical)| {
                        crate::services::tmux_common::claude_session_auth(logical, session).ok()?
                    });
                claude_footer(channel, selection, profile.as_deref(), own, now)
            }
            "codex" => {
                selection.and_then(|selection| cached_codex(&CACHE, channel, selection, now))
            }
            _ => None,
        }
    } else {
        None
    };
    Snapshot { quota, statusline }
}

pub fn legacy_started(raw: &str) -> Option<DateTime<Utc>> {
    chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S")
        .ok()?
        .and_local_timezone(chrono::Local)
        .single()
        .map(|started| started.with_timezone(&Utc))
}

#[cfg(test)]
#[path = "quota_tests.rs"]
pub(crate) mod tests;
