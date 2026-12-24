use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct DecisionGateConfig {
    pub enabled: bool,
    pub features: Features,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct Features {
    pub api: FeaturePolicy,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(from = "FeatureOverrides")]
pub struct FeaturePolicy {
    pub enabled: bool,
    pub deadline_ms: u64,
}

impl Default for DecisionGateConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            features: Features::default(),
        }
    }
}

impl Default for FeaturePolicy {
    fn default() -> Self {
        FeatureOverrides::default().into()
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct FeatureOverrides {
    enabled: Option<bool>,
    deadline_ms: Option<u64>,
}

impl From<FeatureOverrides> for FeaturePolicy {
    fn from(overrides: FeatureOverrides) -> Self {
        Self {
            enabled: overrides.enabled.unwrap_or(true),
            deadline_ms: overrides.deadline_ms.unwrap_or(5000),
        }
    }
}

impl DecisionGateConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            (1..=5000).contains(&self.features.api.deadline_ms),
            "decision_gate deadline_ms must be 1..=5000"
        );
        Ok(())
    }
}
