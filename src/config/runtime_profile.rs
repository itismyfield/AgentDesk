use serde::{Deserialize, Serialize};

use super::*;

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeProfile {
    #[default]
    Full,
    #[serde(alias = "worker")]
    Runner,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct RuntimeModulePlan {
    pub gateway: bool,
    pub dashboard: bool,
    pub admin_api: bool,
    #[serde(rename = "leader_services")]
    pub hub_services: bool,
}

impl RuntimeProfile {
    pub fn is_full(&self) -> bool {
        matches!(self, Self::Full)
    }

    pub fn standby_notice(self) -> String {
        format!("  ▸ Cluster runtime {self:?}: keeping HTTP and runner heartbeat online")
    }

    pub fn modules(self) -> RuntimeModulePlan {
        let full = self.is_full();
        RuntimeModulePlan {
            gateway: full,
            dashboard: full,
            admin_api: full,
            hub_services: full,
        }
    }

    pub(super) fn validate(self, cluster: &ClusterConfig) -> anyhow::Result<()> {
        if self == Self::Runner {
            anyhow::ensure!(
                cluster.enabled && cluster.role == ClusterRole::Runner,
                "cluster.runtime_profile=runner requires cluster.enabled=true and role=runner"
            );
            anyhow::ensure!(
                cluster.intake_routing.enabled
                    && cluster.intake_routing.mode != ClusterIntakeRoutingMode::Disabled,
                "cluster.runtime_profile=runner requires enabled intake routing in observe or enforce mode"
            );
        }
        Ok(())
    }

    pub(crate) fn serialize_registry<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(match self {
            Self::Full => "full",
            Self::Runner => "worker",
        })
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct GatewayHandbackBreakerConfig {
    pub enabled: bool,
    pub window_secs: u64,
    pub max_empty: usize,
    pub suppress_secs: u64,
}

impl Default for GatewayHandbackBreakerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            window_secs: 600,
            max_empty: 2,
            suppress_secs: 1800,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct ClusterConfig {
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    pub role: ClusterRole,
    #[serde(skip_serializing_if = "is_default")]
    pub runtime_profile: RuntimeProfile,
    pub heartbeat_interval_secs: u64,
    pub lease_ttl_secs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gateway_preferred_instance_id: Option<String>,
    pub gateway_yield_grace_secs: u64,
    pub gateway_lease_idle_expiry_secs: u64,
    pub gateway_handback_breaker: GatewayHandbackBreakerConfig,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(skip_serializing_if = "serde_json::Map::is_empty")]
    pub capabilities: serde_json::Map<String, serde_json::Value>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub nodes: BTreeMap<String, ClusterNodeConfig>,
    #[serde(skip_serializing_if = "is_default")]
    pub intake_routing: ClusterIntakeRoutingConfig,
}

impl ClusterConfig {
    pub(crate) const STANDALONE_NODE: &str = "single-node";

    pub fn node_name(&self) -> Option<String> {
        match self.instance_id.as_deref().map(str::trim) {
            None | Some("") => (!self.enabled).then(|| Self::STANDALONE_NODE.into()),
            Some(Self::STANDALONE_NODE) if self.enabled => {
                Some(crate::services::platform::hostname_short())
            }
            Some(name) => Some(name.to_owned()),
        }
    }

    pub fn preferred_node(&self) -> Option<String> {
        let preferred = self.gateway_preferred_instance_id.as_deref()?.trim();
        match preferred {
            "" => None,
            id if Some(id) == self.instance_id.as_deref().map(str::trim) => self.node_name(),
            id => Some(id.to_owned()),
        }
    }
}

impl Default for ClusterConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            instance_id: None,
            role: ClusterRole::default(),
            runtime_profile: RuntimeProfile::default(),
            heartbeat_interval_secs: default_cluster_heartbeat_interval_secs(),
            lease_ttl_secs: default_cluster_lease_ttl_secs(),
            api_base_url: None,
            gateway_preferred_instance_id: None,
            gateway_yield_grace_secs: default_gateway_yield_grace_secs(),
            gateway_lease_idle_expiry_secs: 300,
            gateway_handback_breaker: GatewayHandbackBreakerConfig::default(),
            labels: Vec::new(),
            capabilities: serde_json::Map::new(),
            nodes: BTreeMap::new(),
            intake_routing: ClusterIntakeRoutingConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ClusterIntakeRoutingConfig {
    pub enabled: bool,
    #[serde(skip_serializing_if = "is_default")]
    pub mode: ClusterIntakeRoutingMode,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub owner_authority_channel_ids: Vec<String>,
    pub forward_pre_claim_timeout_secs: u64,
    pub stale_claim_recovery_secs: u64,
    pub max_attempts_per_message: u32,
    pub retry_authorization_secs: u64,
    pub input_fallback_enabled: bool,
    #[serde(skip_serializing_if = "is_default")]
    pub input_fallback_scope: InputFallbackScope,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub input_fallback_pilot_channel_ids: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub input_fallback_pair_instance_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InputFallbackScope {
    #[default]
    Pilot,
    Derived,
}

impl Default for ClusterIntakeRoutingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: ClusterIntakeRoutingMode::default(),
            owner_authority_channel_ids: Vec::new(),
            forward_pre_claim_timeout_secs: default_intake_forward_pre_claim_timeout_secs(),
            stale_claim_recovery_secs: default_intake_stale_claim_recovery_secs(),
            max_attempts_per_message: default_intake_max_attempts_per_message(),
            retry_authorization_secs: default_intake_retry_authorization_secs(),
            input_fallback_enabled: false,
            input_fallback_scope: InputFallbackScope::default(),
            input_fallback_pilot_channel_ids: Vec::new(),
            input_fallback_pair_instance_ids: Vec::new(),
        }
    }
}
