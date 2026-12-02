use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Local, NaiveDateTime, TimeZone, Utc};

// Offsetless legacy timestamps use this host's local wall clock.
// Reject ambiguous or nonexistent local times instead of guessing an instant.
pub(crate) fn parse_timestamp(value: &str) -> Result<DateTime<Utc>> {
    parse_timestamp_in_timezone(value, &Local)
}

fn parse_timestamp_in_timezone<Tz: TimeZone>(value: &str, zone: &Tz) -> Result<DateTime<Utc>> {
    let value = value.trim();
    if let Ok(timestamp) = DateTime::parse_from_rfc3339(value)
        .or_else(|_| DateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f%#z"))
    {
        return Ok(timestamp.with_timezone(&Utc));
    }
    let naive = NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S%.f"))
        .with_context(|| format!("invalid timestamp: {value}"))?;
    zone.from_local_datetime(&naive)
        .single()
        .map(|timestamp| timestamp.with_timezone(&Utc))
        .ok_or_else(|| anyhow!("ambiguous or nonexistent local timestamp: {value}"))
}
