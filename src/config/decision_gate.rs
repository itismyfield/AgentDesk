use serde::{Deserialize, Deserializer, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct DecisionGateConfig {
    pub enabled: bool,
    pub features: Features,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Features {
    pub api: FeaturePolicy,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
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

impl Default for Features {
    fn default() -> Self {
        Self {
            api: FeaturePolicy {
                enabled: true,
                deadline_ms: 5000,
            },
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct FeatureOverrides {
    enabled: Option<bool>,
    deadline_ms: Option<u64>,
}

impl FeatureOverrides {
    fn apply(self, policy: &mut FeaturePolicy) {
        if let Some(enabled) = self.enabled {
            policy.enabled = enabled;
        }
        if let Some(deadline_ms) = self.deadline_ms {
            policy.deadline_ms = deadline_ms;
        }
    }
}

impl<'de> Deserialize<'de> for Features {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Overrides {
            api: FeatureOverrides,
        }
        let overrides = Overrides::deserialize(deserializer)?;
        let mut features = Self::default();
        overrides.api.apply(&mut features.api);
        Ok(features)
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
