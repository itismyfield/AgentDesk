#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use crate::config::{TestEnvVarGuard, test_env_lock::acquire_shared_test_env_lock};
    use crate::services::observability::retention::legacy_env_retention_days_for_test;

    fn parse_days(raw: Option<&str>, default_days: i64) -> i64 {
        const KEY: &str = "RETENTION_DAYS_TEST_INPUT";
        let _env = acquire_shared_test_env_lock();
        let _input = match raw {
            Some(raw) => {
                TestEnvVarGuard::set_value_after_shared_test_env_lock(KEY, OsStr::new(raw))
            }
            None => TestEnvVarGuard::remove_after_shared_test_env_lock(KEY),
        };
        legacy_env_retention_days_for_test(KEY, default_days)
    }

    #[test]
    fn new_retention_keys_never_turn_cleanup_off() {
        for default_days in [7, 90] {
            for raw in [Some("0"), Some("-3"), Some("abc"), Some("99999"), None] {
                assert_eq!(parse_days(raw, default_days), default_days, "{raw:?}");
            }
            assert_eq!(parse_days(Some("14"), default_days), 14);
            assert_eq!(parse_days(Some("3650"), default_days), 3650);
        }
    }
}
