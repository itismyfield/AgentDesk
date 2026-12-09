use super::types::{Feature, OffReason, Scope};
use crate::config::decision_gate::{DecisionGateConfig, normalize_repository};
use std::time::Duration;

pub(super) fn resolve(config: &DecisionGateConfig, scope: &Scope) -> Result<Duration, OffReason> {
    if !config.enabled {
        return Err(OffReason::GlobalDisabled);
    }
    let policy = match scope.feature {
        Feature::Api => &config.features.api,
        Feature::IssueDuplicate => &config.features.issue_duplicate,
        #[cfg(any(test, feature = "test-support"))]
        Feature::HostAssignment => &config.features.host_assignment,
        #[cfg(any(test, feature = "test-support"))]
        Feature::RoutinePrecheck => &config.features.routine_precheck,
    };
    if !policy.enabled {
        return Err(OffReason::FeatureDisabled);
    }
    if let Some(repo) = &scope.repository {
        let enabled = normalize_repository(repo)
            .and_then(|repo| config.repositories.get(&repo))
            .is_some_and(|policy| policy.enabled);
        if !enabled {
            return Err(OffReason::RepositoryDisabled);
        }
    }
    Ok(Duration::from_millis(policy.deadline_ms))
}
