use crate::services::provider::ProviderKind;
use chrono::{DateTime, Datelike, NaiveDateTime, NaiveTime, TimeDelta, TimeZone, Utc};
use chrono_tz::{Asia::Seoul, Tz};
use regex::Regex;
use std::sync::LazyLock;

static RESET_TIME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?ix)
        \bresets?\s+in\s+(?<remaining>(?:[0-9]+[dhms][\x20\t]*)*[0-9]+[dhms])\b
        | "resets_at"\s*:\s*(?<epoch>[0-9]+)\s*[,}]
        | (?:\b(?:resets?|try\s+again)\s+at\s+|"quotaResetTime"\s*:\s*")
          (?<timestamp>[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}
            (?:\.[0-9]+)?(?:Z|[+-][0-9]{2}:[0-9]{2}))\b
        | \bresets?(?:\s+at)?\s+(?<clock>[0-9]{1,2}(?::[0-9]{2})?\s*[ap]m)
          \s*\((?<zone>[A-Za-z0-9_/+-]+)\)"#,
    )
    .expect("valid provider quota reset pattern")
});

static CODEX_RESET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)\btry\s+again\s+at\s+
        (?<month_day>[a-z]{3,9}\s+[0-9]{1,2})(?<suffix>st|nd|rd|th),\s+
        (?<year_time>[0-9]{4}\s+[0-9]{1,2}:[0-9]{2}\s+[ap]m)\b",
    )
    .expect("valid Codex quota reset pattern")
});

pub(super) fn from_error(
    provider_name: &str,
    error: &str,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let reset = RESET_TIME.captures_iter(error).find_map(|reset| {
        if let Some(remaining) = reset.name("remaining") {
            now.checked_add_signed(parse_remaining(&remaining.as_str().to_ascii_lowercase())?)
        } else if let Some(epoch) = reset.name("epoch") {
            DateTime::from_timestamp(epoch.as_str().parse().ok()?, 0)
        } else if let Some(timestamp) = reset.name("timestamp") {
            DateTime::parse_from_rfc3339(timestamp.as_str())
                .ok()
                .map(|time| time.to_utc())
        } else {
            let zone: Tz = reset.name("zone")?.as_str().parse().ok()?;
            next_reset_in_zone(reset.name("clock")?.as_str(), zone, now)
        }
    });
    if reset.is_some() || provider_name != ProviderKind::Codex.display_name() {
        return reset;
    }
    CODEX_RESET.captures_iter(error).find_map(|reset| {
        let date = format!("{} {}", &reset["month_day"], &reset["year_time"]);
        let local = NaiveDateTime::parse_from_str(&date, "%B %d %Y %I:%M %p").ok()?;
        let suffix = match local.day() {
            1 | 21 | 31 => "st",
            2 | 22 => "nd",
            3 | 23 => "rd",
            _ => "th",
        };
        if !reset["suffix"].eq_ignore_ascii_case(suffix) {
            return None;
        }
        Some(local.and_local_timezone(Seoul).single()?.to_utc())
    })
}

fn parse_remaining(remaining: &str) -> Option<TimeDelta> {
    let mut seconds = 0_i64;
    for component in remaining.split_inclusive(['d', 'h', 'm', 's']) {
        let (amount, unit) = component.split_at(component.len() - 1);
        let amount: i64 = amount.trim_start().parse().ok()?;
        let seconds_per_unit = match unit {
            "d" => 86_400,
            "h" => 3_600,
            "m" => 60,
            "s" => 1,
            _ => return None,
        };
        seconds = seconds.checked_add(amount.checked_mul(seconds_per_unit)?)?;
    }
    TimeDelta::try_seconds(seconds)
}

fn next_reset_in_zone(clock: &str, zone: Tz, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let clock = if clock.contains(':') {
        NaiveTime::parse_from_str(clock, "%I:%M %p")
    } else {
        let (hour, period) = clock.split_at(clock.len() - 2);
        NaiveTime::parse_from_str(&format!("{}:00 {period}", hour.trim_end()), "%I:%M %p")
    }
    .ok()?;
    let local_now = now.with_timezone(&zone);
    // A clock with a named zone but no date refers to its next occurrence.
    let mut date = local_now.date_naive();
    if clock < local_now.time() {
        date = date.succ_opt()?;
    }
    zone.from_local_datetime(&date.and_time(clock))
        .single()
        .map(|reset| reset.to_utc())
}
