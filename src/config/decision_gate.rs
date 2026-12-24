use serde::{Deserialize, Deserializer, Serialize};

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

#[derive(Debug, Clone, Serialize, PartialEq)]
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
        Self {
            enabled: true,
            deadline_ms: 5000,
        }
    }
}

impl<'de> Deserialize<'de> for FeaturePolicy {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Overrides {
            enabled: Option<bool>,
            deadline_ms: Option<u64>,
        }
        let overrides = Overrides::deserialize(deserializer)?;
        let defaults = Self::default();
        Ok(Self {
            enabled: overrides.enabled.unwrap_or(defaults.enabled),
            deadline_ms: overrides.deadline_ms.unwrap_or(defaults.deadline_ms),
        })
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
