use std::time::{Duration, Instant};

pub(crate) const RATE_LIMIT_SYNC_BASE_INTERVAL: Duration = Duration::from_secs(120);
pub(crate) const RATE_LIMIT_SYNC_MAX_BACKOFF: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ClaudeUsageRateLimited {
    pub(crate) retry_after: Option<Duration>,
    pub(crate) buckets: Vec<serde_json::Value>,
}

impl std::fmt::Display for ClaudeUsageRateLimited {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Claude usage fetch rate limited (429")?;
        match self.retry_after {
            Some(after) => write!(f, ", retry-after {}s)", after.as_secs()),
            None => write!(f, ")"),
        }
    }
}

impl std::error::Error for ClaudeUsageRateLimited {}

pub(crate) fn parse_retry_after(
    value: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<Duration> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let at = chrono::DateTime::parse_from_rfc2822(value).ok()?;
    let delta = at.with_timezone(&chrono::Utc) - now;
    delta.to_std().ok()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ClaudeSyncOutcome {
    Success,
    RateLimited { retry_after: Option<Duration> },
    OtherError,
}

#[derive(Debug)]
pub(crate) struct ClaudeSyncBackoff {
    base: Duration,
    max: Duration,
    next_exponential: Duration,
    consecutive_rate_limits: u32,
    not_before: Option<Instant>,
}

impl ClaudeSyncBackoff {
    pub(crate) fn new(base: Duration, max: Duration) -> Self {
        Self {
            base,
            max: max.max(base),
            next_exponential: base,
            consecutive_rate_limits: 0,
            not_before: None,
        }
    }

    pub(crate) fn should_attempt(&self, now: Instant) -> bool {
        self.not_before.is_none_or(|not_before| now >= not_before)
    }

    pub(crate) fn remaining(&self, now: Instant) -> Duration {
        self.not_before.map_or(Duration::ZERO, |not_before| {
            not_before.saturating_duration_since(now)
        })
    }

    pub(crate) fn consecutive_rate_limits(&self) -> u32 {
        self.consecutive_rate_limits
    }

    pub(crate) fn release_hold(&mut self) {
        self.not_before = None;
    }

    pub(crate) fn record(&mut self, outcome: ClaudeSyncOutcome, now: Instant) -> Duration {
        match outcome {
            ClaudeSyncOutcome::Success => {
                self.next_exponential = self.base;
                self.consecutive_rate_limits = 0;
                self.not_before = None;
                self.base
            }
            ClaudeSyncOutcome::OtherError => {
                self.not_before = None;
                self.base
            }
            ClaudeSyncOutcome::RateLimited { retry_after } => {
                self.consecutive_rate_limits = self.consecutive_rate_limits.saturating_add(1);
                let delay = match retry_after {
                    Some(retry_after) if retry_after > self.base => retry_after.min(self.max),
                    _ => {
                        let delay = self.next_exponential.min(self.max);
                        self.next_exponential = delay.saturating_mul(2).min(self.max);
                        delay
                    }
                };
                self.not_before = Some(now + delay);
                delay
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn backoff() -> ClaudeSyncBackoff {
        ClaudeSyncBackoff::new(RATE_LIMIT_SYNC_BASE_INTERVAL, RATE_LIMIT_SYNC_MAX_BACKOFF)
    }

    fn secs(value: u64) -> Duration {
        Duration::from_secs(value)
    }

    fn limited(retry_after: Option<u64>) -> ClaudeSyncOutcome {
        ClaudeSyncOutcome::RateLimited {
            retry_after: retry_after.map(secs),
        }
    }

    #[test]
    fn exponential_backoff_doubles_and_caps_at_thirty_minutes() {
        let mut backoff = backoff();
        let mut at = Instant::now();
        for expected in [120_u64, 240, 480, 960, 1800, 1800] {
            assert_eq!(backoff.record(limited(None), at), secs(expected));
            assert!(!backoff.should_attempt(at + secs(expected - 1)));
            assert!(backoff.should_attempt(at + secs(expected)));
            assert_eq!(backoff.remaining(at), secs(expected));
            backoff.release_hold();
            assert!(backoff.should_attempt(at));
            at += secs(expected);
        }
        assert_eq!(backoff.consecutive_rate_limits(), 6);
        assert_eq!(backoff.record(limited(None), at), secs(1800));
        assert!(!backoff.should_attempt(at + secs(1799)));
    }

    #[test]
    fn success_after_backoff_returns_to_base_interval() {
        let mut backoff = backoff();
        let t0 = Instant::now();
        assert!(backoff.should_attempt(t0));
        assert_eq!(backoff.record(ClaudeSyncOutcome::Success, t0), secs(120));
        backoff.record(limited(None), t0);
        assert_eq!(
            backoff.record(ClaudeSyncOutcome::OtherError, t0 + secs(120)),
            secs(120)
        );
        assert!(backoff.should_attempt(t0 + secs(120)));
        assert_eq!(backoff.consecutive_rate_limits(), 1);
        assert_eq!(backoff.record(limited(None), t0 + secs(120)), secs(240));
        backoff.record(limited(None), t0 + secs(360));
        assert_eq!(backoff.consecutive_rate_limits(), 3);

        let t_ok = t0 + secs(600);
        assert_eq!(backoff.record(ClaudeSyncOutcome::Success, t_ok), secs(120));
        assert!(backoff.should_attempt(t_ok));
        assert_eq!(backoff.consecutive_rate_limits(), 0);
        assert_eq!(backoff.record(limited(None), t_ok), secs(120));
        assert_eq!(backoff.consecutive_rate_limits(), 1);
    }

    #[test]
    fn retry_after_above_base_is_honoured_at_or_below_climbs_the_ladder() {
        let mut backoff = backoff();
        let t0 = Instant::now();
        assert_eq!(backoff.record(limited(Some(300)), t0), secs(300));
        assert!(!backoff.should_attempt(t0 + secs(299)));
        assert!(backoff.should_attempt(t0 + secs(300)));
        assert_eq!(backoff.record(limited(Some(86_400)), t0), secs(1800));
        let headers = [0, 5, 120, 0, 0, 0];
        for (header, expected) in headers.into_iter().zip([120, 240, 480, 960, 1800, 1800]) {
            assert_eq!(backoff.record(limited(Some(header)), t0), secs(expected));
        }
        assert_eq!(backoff.consecutive_rate_limits(), 8);
        backoff.record(ClaudeSyncOutcome::Success, t0);
        assert_eq!(backoff.record(limited(Some(0)), t0), secs(120));
    }

    #[test]
    fn parses_retry_after_seconds_and_http_date() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-09-05T06:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        for (value, expected) in [
            ("120", Some(120)),
            (" 7 ", Some(7)),
            ("Sat, 05 Sep 2026 06:05:00 GMT", Some(300)),
            ("Sat, 05 Sep 2026 05:59:00 GMT", None),
            ("", None),
            ("soon", None),
            ("-5", None),
        ] {
            assert_eq!(
                parse_retry_after(value, now),
                expected.map(secs),
                "{value:?}"
            );
        }
        let buckets = Vec::new();
        let retry_after = Some(secs(42));
        let error = anyhow::Error::new(ClaudeUsageRateLimited {
            retry_after,
            buckets,
        });
        let typed = error.downcast_ref::<ClaudeUsageRateLimited>();
        assert_eq!(typed.and_then(|typed| typed.retry_after), retry_after);
        assert!(error.to_string().contains("429, retry-after 42s"));
    }
}
