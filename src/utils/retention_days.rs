use std::env::{self, VarError};
use std::sync::Once;

pub(crate) fn env_retention_days_or_off(var: &str, default_days: i64) -> i64 {
    env::var(var)
        .ok()
        .and_then(|raw| raw.trim().parse::<i64>().ok())
        .filter(|value| *value >= 0)
        .unwrap_or(default_days)
}

pub(crate) fn env_positive_retention_days(var: &str, default_days: i64) -> i64 {
    static WARN_INVALID: Once = Once::new();

    let raw = env::var(var);
    if let Some(days) = parse_positive_days(raw.as_deref().ok()) {
        return days;
    }
    if !matches!(raw, Err(VarError::NotPresent)) {
        WARN_INVALID.call_once(|| {
            tracing::warn!(
                var,
                default_days,
                "retention days must be in 1..=3650; using default"
            );
        });
    }
    default_days
}

fn parse_positive_days(raw: Option<&str>) -> Option<i64> {
    raw.and_then(|value| value.trim().parse::<i64>().ok())
        .filter(|days| (0..=3650).contains(days))
}

#[cfg(test)]
mod tests {
    use super::parse_positive_days;

    #[test]
    fn new_retention_keys_never_turn_cleanup_off() {
        for default_days in [7, 90] {
            for raw in [Some("0"), Some("-3"), Some("abc"), Some("3651"), None] {
                assert_eq!(
                    parse_positive_days(raw).unwrap_or(default_days),
                    default_days,
                    "{raw:?}"
                );
            }
        }
        assert_eq!(parse_positive_days(Some("14")), Some(14));
        assert_eq!(parse_positive_days(Some("3650")), Some(3650));
    }
}
