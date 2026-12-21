pub mod api;
pub mod auth {
    /// Compare bearer/admin tokens without short-circuiting on the first mismatch.
    ///
    /// The loop always consumes exactly the expected token length. A caller-controlled
    /// token therefore cannot increase comparison work, while equal-prefix and
    /// same-length probes still avoid an early byte-mismatch exit.
    pub fn constant_time_token_eq(expected: &str, supplied: &str) -> bool {
        let expected = expected.as_bytes();
        let supplied = supplied.as_bytes();
        let mut diff = 0;

        for index in 0..expected.len() {
            let expected_byte = expected[index];
            let supplied_byte = supplied.get(index).copied().unwrap_or(0);
            diff |= expected_byte ^ supplied_byte;
        }

        diff == 0 && expected.len() == supplied.len()
    }

    #[cfg(test)]
    mod tests {
        use super::constant_time_token_eq;

        #[test]
        fn constant_time_token_eq_accepts_exact_match() {
            assert!(constant_time_token_eq("secret-token", "secret-token"));
        }

        #[test]
        fn constant_time_token_eq_rejects_same_length_mismatch() {
            assert!(!constant_time_token_eq("secret-token", "secret-taken"));
        }

        #[test]
        fn constant_time_token_eq_rejects_prefix_and_length_mismatch() {
            assert!(!constant_time_token_eq("secret-token", "secret"));
            assert!(!constant_time_token_eq("secret", "secret-token"));
        }
    }
}
pub mod bridge_deadline;
pub use adk_base::utils::dag;
pub mod discord;
mod env_flag;
pub use env_flag::env_flag;

#[cfg(any(test, feature = "test-support"))]
pub fn parse_env_flag_for_test(name: &str, raw: Option<&str>, default: bool) -> bool {
    raw.map_or(default, |raw| env_flag::parse_value(name, raw, default))
}

pub use adk_base::utils::format;
pub use adk_base::utils::github_links;
pub use adk_base::utils::home_path;
pub mod http_status {
    use axum::http::StatusCode;

    /// Maps the health server's status line back to a `StatusCode`; unknown lines become 500.
    pub fn parse_health_status_code(status: &str) -> StatusCode {
        match status {
            "200 OK" => StatusCode::OK,
            "400 Bad Request" => StatusCode::BAD_REQUEST,
            "403 Forbidden" => StatusCode::FORBIDDEN,
            "404 Not Found" => StatusCode::NOT_FOUND,
            "409 Conflict" => StatusCode::CONFLICT,
            "422 Unprocessable Entity" => StatusCode::UNPROCESSABLE_ENTITY,
            "500 Internal Server Error" => StatusCode::INTERNAL_SERVER_ERROR,
            "502 Bad Gateway" => StatusCode::BAD_GATEWAY,
            "503 Service Unavailable" => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}
pub mod input_validation;
pub mod loopback_url;
pub mod observed_task;
pub mod parsed_bytes;
pub use adk_base::utils::redact;
pub(crate) mod retention_days {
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
            .filter(|days| (1..=3650).contains(days))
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
}
pub mod secret_file;
// #1099/#3792 WIP detector used by the Discord turn-end warning facade.
pub mod wip_detect;
