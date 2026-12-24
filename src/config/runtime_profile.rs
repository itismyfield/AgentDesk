//! Boot-time module selection, independent from cluster lease ownership.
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
        if let Some(slots) = cluster.execution_slots {
            anyhow::ensure!(
                cluster.enabled && (1..=1024).contains(&slots),
                "execution_slots requires enabled cluster and a value from 1 to 1024"
            );
        }
        if cluster.intake_routing.capacity_aware {
            anyhow::ensure!(
                cluster.enabled && cluster.intake_routing.enabled,
                "capacity_aware requires cluster and intake routing"
            );
        }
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

    /// Schema-1 probes are also consumed by nodes that have not upgraded yet.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runner_profile_is_explicit_validated_and_does_not_change_legacy_roles() {
        for role in ["hub", "runner", "leader", "auto", "worker"] {
            let legacy: ClusterConfig = serde_yaml::from_str(&format!("role: {role}")).unwrap();
            assert_eq!(legacy.runtime_profile, RuntimeProfile::Full);
            assert!(legacy.runtime_profile.modules().gateway);
            assert!(legacy.runtime_profile.validate(&legacy).is_ok());
        }
        assert!(serde_yaml::from_str::<ClusterConfig>("runtime_profile: typo").is_err());
        let mut cluster = ClusterConfig {
            runtime_profile: RuntimeProfile::Runner,
            enabled: true,
            role: ClusterRole::Runner,
            ..Default::default()
        };
        assert!(cluster.runtime_profile.validate(&cluster).is_err());
        cluster.intake_routing.enabled = true;
        assert!(cluster.runtime_profile.validate(&cluster).is_ok());
        assert_eq!(
            serde_json::to_value(cluster.runtime_profile.modules()).unwrap(),
            serde_json::json!({"gateway":false,"dashboard":false,"admin_api":false,"leader_services":false})
        );
        cluster.role = ClusterRole::Auto;
        assert!(cluster.runtime_profile.validate(&cluster).is_err());
        cluster.role = ClusterRole::Runner;
        cluster.enabled = false;
        assert!(cluster.runtime_profile.validate(&cluster).is_err());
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
    /// Maximum simultaneous provider turns on this node; restart to change.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_slots: Option<u32>,
    pub heartbeat_interval_secs: u64,
    pub lease_ttl_secs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_base_url: Option<String>,
    /// #4351: instance that should own the Discord gateway singleton lease — in
    /// practice, the node every conversational tmux session runs on. `None` keeps
    /// the pre-#4351 first-come behavior. Yield protocol and failover semantics:
    /// `discord::runtime_bootstrap::gateway_lease`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gateway_preferred_instance_id: Option<String>,
    /// #4351: how long a non-preferred node stands by for the preferred node
    /// before taking the lease itself. Only consulted while the preferred node is
    /// online and advertising gateway intent.
    pub gateway_yield_grace_secs: u64,
    /// Seconds a gateway lease session may sit idle before PostgreSQL ends it and
    /// frees the lock; `0` disables the expiry. Keep it well above the 15s keepalive.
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

impl Default for ClusterConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            instance_id: None,
            role: ClusterRole::default(),
            runtime_profile: RuntimeProfile::default(),
            execution_slots: None,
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
    pub capacity_aware: bool,
    pub enabled: bool,
    #[serde(skip_serializing_if = "is_default")]
    pub mode: ClusterIntakeRoutingMode,
    /// Raw top-level Discord channel IDs opted into owner-authority planning.
    /// A valid loaded config with an empty list is an explicit known-empty
    /// opt-out scope; a config that failed to load is represented as unknown by
    /// the effective routing snapshot instead of by this field.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub owner_authority_channel_ids: Vec<String>,
    pub forward_pre_claim_timeout_secs: u64,
    pub stale_claim_recovery_secs: u64,
    pub max_attempts_per_message: u32,
    pub retry_authorization_secs: u64,
    /// Global kill switch for new home/peer fallback selection.
    pub input_fallback_enabled: bool,
    #[serde(skip_serializing_if = "is_default")]
    pub input_fallback_scope: InputFallbackScope,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub input_fallback_pilot_channel_ids: Vec<String>,
    /// The two approved Mac instance IDs; anything else leaves fallback off.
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
            capacity_aware: false,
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
