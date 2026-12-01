//! Standby that is this node's configured `cluster.role`, never inferred from lease ownership:
//! an Auto or Hub node running standby has failed over, so it stays degraded.

use crate::config::{ClusterConfig, ClusterRole};

/// A runner never contends for the gateway, so its standby is the role and not a failover.
pub(crate) fn standby_is_role_expected(cluster: &ClusterConfig) -> bool {
    cluster.enabled && cluster.role == ClusterRole::Runner
}

/// The live configured role; an unreadable config keeps standby degraded.
macro_rules! __adk_probe_item_12_1 {
    ($__vis0:vis) => {
$__vis0 fn configured_runner() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(runner) = TEST_OVERRIDE.with(std::cell::Cell::get) {
        return runner;
    }
    crate::config_live_reload::current()
        .is_some_and(|config| standby_is_role_expected(&config.cluster))
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_12_1!(pub(crate));
#[cfg(feature = "test-support")]
__adk_probe_item_12_1!(pub);

/// Body field that marks a `cluster_standby` node whose standby is its configured role; the
/// deploy readiness predicate accepts a healthy standby only with it.
pub(crate) const STANDBY_EXPECTED_FIELD: &str = "standby_expected";
/// Body field listing the standby reasons the configured role makes normal.
pub(crate) const ROLE_EXPECTED_REASONS_FIELD: &str = "role_expected_reasons";

/// Publish the role-expected reasons of every provider plus `node_reasons`, and the marker
/// when the node is a configured-role standby. Nothing is added when there is nothing to say.
macro_rules! __adk_probe_item_29_1 {
    ($__vis0:vis) => {
$__vis0 fn attach(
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
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_29_1!(pub(crate));
#[cfg(feature = "test-support")]
__adk_probe_item_29_1!(pub);

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Restores the previous override on drop; thread-local so concurrent tests keep their own.
macro_rules! __adk_probe_item_59_1 {
    ($__vis0:vis) => {
#[cfg(any(test, feature = "test-support"))]
$__vis0 struct ConfiguredRunnerOverride(Option<bool>);
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_59_1!(pub(crate));
#[cfg(feature = "test-support")]
__adk_probe_item_59_1!(pub);

macro_rules! __adk_probe_item_62_1 {
    ($__vis0:vis) => {
#[cfg(any(test, feature = "test-support"))]
$__vis0 fn set_configured_runner_for_tests(runner: bool) -> ConfiguredRunnerOverride {
    ConfiguredRunnerOverride(TEST_OVERRIDE.with(|cell| cell.replace(Some(runner))))
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_62_1!(pub(crate));
#[cfg(feature = "test-support")]
__adk_probe_item_62_1!(pub);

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
