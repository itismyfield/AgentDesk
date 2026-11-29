//! Standby that is this node's configured `cluster.role`; stub until the judgment lands.

use crate::config::ClusterConfig;

pub(crate) fn standby_is_role_expected(_cluster: &ClusterConfig) -> bool {
    false
}

pub(crate) fn configured_runner() -> bool {
    false
}

pub(crate) fn attach(
    _json: &mut serde_json::Value,
    _cluster_standby: bool,
    _runner: bool,
    _node_reasons: Vec<serde_json::Value>,
) {
}

#[cfg(test)]
pub(crate) struct ConfiguredRunnerOverride;

#[cfg(test)]
pub(crate) fn set_configured_runner_for_tests(_runner: bool) -> ConfiguredRunnerOverride {
    ConfiguredRunnerOverride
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
