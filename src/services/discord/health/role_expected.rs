use crate::config::{ClusterConfig, ClusterRole};

pub fn standby_is_role_expected(cluster: &ClusterConfig) -> bool {
    cluster.enabled && cluster.role == ClusterRole::Runner
}

pub fn configured_runner() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(runner) = TEST_OVERRIDE.with(std::cell::Cell::get) {
        return runner;
    }
    crate::config_live_reload::current()
        .is_some_and(|config| standby_is_role_expected(&config.cluster))
}

pub const STANDBY_EXPECTED_FIELD: &str = "standby_expected";
pub const ROLE_EXPECTED_REASONS_FIELD: &str = "role_expected_reasons";

pub fn attach(
    json: &mut serde_json::Value,
    cluster_standby: bool,
    runner: bool,
    node_reasons: Vec<serde_json::Value>,
) {
    let providers = json.get("providers").and_then(serde_json::Value::as_array);
    let reasons: Vec<serde_json::Value> = providers
        .into_iter()
        .flatten()
        .filter_map(|provider| provider.get(ROLE_EXPECTED_REASONS_FIELD)?.as_array())
        .flatten()
        .cloned()
        .chain(node_reasons)
        .collect();
    if !reasons.is_empty() {
        json[ROLE_EXPECTED_REASONS_FIELD] = serde_json::Value::Array(reasons);
    }
    if cluster_standby && runner {
        json[STANDBY_EXPECTED_FIELD] = serde_json::json!(true);
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
pub struct ConfiguredRunnerOverride(Option<bool>);

#[cfg(any(test, feature = "test-support"))]
pub fn set_configured_runner_for_tests(runner: bool) -> ConfiguredRunnerOverride {
    ConfiguredRunnerOverride(TEST_OVERRIDE.with(|cell| cell.replace(Some(runner))))
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for ConfiguredRunnerOverride {
    fn drop(&mut self) {
        TEST_OVERRIDE.with(|cell| cell.set(self.0));
    }
}

#[cfg(test)]
mod tests {
    use super::standby_is_role_expected;
    use crate::config::{ClusterConfig, ClusterRole};

    #[test]
    fn only_an_enabled_runner_makes_standby_role_expected() {
        for (enabled, role, expected) in [
            (true, ClusterRole::Runner, true),
            (true, ClusterRole::Auto, false),
            (true, ClusterRole::Hub, false),
            (false, ClusterRole::Runner, false),
        ] {
            let cluster = ClusterConfig {
                enabled,
                role,
                ..ClusterConfig::default()
            };
            assert_eq!(
                standby_is_role_expected(&cluster),
                expected,
                "{enabled} {role:?}"
            );
        }
    }
}
