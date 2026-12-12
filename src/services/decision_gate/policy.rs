use super::types::{Feature, OffReason, Scope};
use crate::config::decision_gate::DecisionGateConfig;
use std::time::Duration;

pub(super) fn resolve(config: &DecisionGateConfig, scope: &Scope) -> Result<Duration, OffReason> {
    if !config.enabled {
        return Err(OffReason::GlobalDisabled);
    }
    let policy = match scope.feature {
        Feature::Api => &config.features.api,
    };
    if !policy.enabled {
        return Err(OffReason::FeatureDisabled);
    }
    Ok(Duration::from_millis(policy.deadline_ms))
}
