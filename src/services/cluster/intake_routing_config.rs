use crate::config::{ClusterIntakeRoutingConfig, ClusterIntakeRoutingMode};

enum_labels!(
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub enum IntakeRoutingMode {
        #[default]
        Disabled => "disabled",
        Observe => "observe",
        Enforce => "enforce",
    }
    pub fn as_str(self) -> &'static str
);

impl IntakeRoutingMode {
    pub(super) fn is_observe(self) -> bool {
        matches!(self, Self::Observe)
    }

    fn from_config(mode: ClusterIntakeRoutingMode) -> Self {
        match mode {
            ClusterIntakeRoutingMode::Disabled => Self::Disabled,
            ClusterIntakeRoutingMode::Observe => Self::Observe,
            ClusterIntakeRoutingMode::Enforce => Self::Enforce,
        }
    }
}

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum IntakeRoutingModeSource {
        ConfigYaml => "yaml",
        EnvOverride => "env_override",
    }
    pub fn as_str(self) -> &'static str
);

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum IntakeRoutingEnvOverride {
        Disabled => "disabled",
        Observe => "observe",
        Enforce => "enforce",
        Invalid => "invalid",
    }
    fn as_str(self) -> &'static str
);

impl IntakeRoutingEnvOverride {
    fn mode(self) -> IntakeRoutingMode {
        match self {
            Self::Disabled | Self::Invalid => IntakeRoutingMode::Disabled,
            Self::Observe => IntakeRoutingMode::Observe,
            Self::Enforce => IntakeRoutingMode::Enforce,
        }
    }
}

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum OwnerAuthorityChannelOptIn {
        OptedIn => "opted_in",
        NotOptedIn => "not_opted_in",
        Unknown => "unknown",
    }
    pub fn as_str(self) -> &'static str
);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectiveIntakeRoutingConfig {
    pub mode: IntakeRoutingMode,
    pub source: IntakeRoutingModeSource,
    pub yaml_enabled: bool,
    pub yaml_mode: ClusterIntakeRoutingMode,
    pub env_override: Option<&'static str>,
    pub warnings: Vec<&'static str>,
    pub owner_authority_channel_ids: Vec<String>,
    pub owner_authority_config_known: bool,
    pub forward_pre_claim_timeout_secs: u64,
    pub stale_claim_recovery_secs: u64,
    pub max_attempts_per_message: u32,
    pub retry_authorization_secs: u64,
}

impl EffectiveIntakeRoutingConfig {
    pub fn mode_is_enforce(&self) -> bool {
        matches!(self.mode, IntakeRoutingMode::Enforce)
    }

    pub fn worker_consumer_should_spawn(&self) -> bool {
        !matches!(self.mode, IntakeRoutingMode::Disabled)
    }

    pub fn owner_authority_channel_opt_in(&self, channel_id: &str) -> OwnerAuthorityChannelOptIn {
        if !self.owner_authority_config_known {
            return OwnerAuthorityChannelOptIn::Unknown;
        }
        if self
            .owner_authority_channel_ids
            .iter()
            .any(|configured| configured.trim() == channel_id)
        {
            OwnerAuthorityChannelOptIn::OptedIn
        } else {
            OwnerAuthorityChannelOptIn::NotOptedIn
        }
    }

    pub(crate) fn status_json(&self) -> serde_json::Value {
        serde_json::json!({
            "enabled": !matches!(self.mode, IntakeRoutingMode::Disabled),
            "mode": self.mode.as_str(),
            "source": self.source.as_str(),
            "owner_authority_allowlist_size": self.owner_authority_channel_ids.len(),
            "owner_authority_config_state": if self.owner_authority_config_known { "known" } else { "unknown" },
            "recent_decision_count": super::intake_routing_telemetry::recent_decision_count(),
            "yaml": {
                "enabled": self.yaml_enabled,
                "mode": self.yaml_mode.as_str(),
                "owner_authority_allowlist_size": self.owner_authority_channel_ids.len(),
                "forward_pre_claim_timeout_secs": self.forward_pre_claim_timeout_secs,
                "stale_claim_recovery_secs": self.stale_claim_recovery_secs,
                "retry_authorization_secs": self.retry_authorization_secs,
            },
            "env_override": self.env_override,
            "warning_count": self.warnings.len(),
            "configuration_warnings": self.warnings,
        })
    }
}

fn parse_intake_routing_env_override(value: &str) -> IntakeRoutingEnvOverride {
    match value.trim().to_ascii_lowercase().as_str() {
        "disabled" | "disable" | "off" | "false" | "0" => IntakeRoutingEnvOverride::Disabled,
        "observe" => IntakeRoutingEnvOverride::Observe,
        "enforce" => IntakeRoutingEnvOverride::Enforce,
        _ => IntakeRoutingEnvOverride::Invalid,
    }
}

fn effective_intake_routing_config_for_with_known(
    config: &ClusterIntakeRoutingConfig,
    env_override: Option<&str>,
    owner_authority_config_known: bool,
) -> EffectiveIntakeRoutingConfig {
    let yaml_mode = if config.enabled {
        IntakeRoutingMode::from_config(config.mode)
    } else {
        IntakeRoutingMode::Disabled
    };
    let parsed_env = env_override.map(parse_intake_routing_env_override);
    let (mode, source) = match parsed_env {
        Some(value) => (value.mode(), IntakeRoutingModeSource::EnvOverride),
        None => (yaml_mode, IntakeRoutingModeSource::ConfigYaml),
    };
    let mut warnings = Vec::new();
    if parsed_env == Some(IntakeRoutingEnvOverride::Invalid) {
        warnings.push("invalid_ADK_INTAKE_ROUTING_MODE_fail_closed");
    }
    if !owner_authority_config_known {
        warnings.push("owner_authority_config_unknown_fail_closed");
    }
    EffectiveIntakeRoutingConfig {
        mode,
        source,
        yaml_enabled: config.enabled,
        yaml_mode: config.mode,
        env_override: parsed_env.map(IntakeRoutingEnvOverride::as_str),
        warnings,
        owner_authority_config_known,
        owner_authority_channel_ids: config.owner_authority_channel_ids.clone(),
        forward_pre_claim_timeout_secs: config.forward_pre_claim_timeout_secs,
        stale_claim_recovery_secs: config.stale_claim_recovery_secs,
        max_attempts_per_message: config.max_attempts_per_message,
        retry_authorization_secs: config.retry_authorization_secs,
    }
}

pub fn effective_intake_routing_config() -> EffectiveIntakeRoutingConfig {
    let (config, owner_authority_config_known) = match crate::config::snapshot() {
        Some(config) => (config.cluster.intake_routing.clone(), true),
        None => {
            tracing::warn!(
                "[intake_router] routing config unavailable; keeping owner-authority fence"
            );
            (ClusterIntakeRoutingConfig::default(), false)
        }
    };
    let env_override = std::env::var("ADK_INTAKE_ROUTING_MODE").ok();
    effective_intake_routing_config_for_with_known(
        &config,
        env_override.as_deref(),
        owner_authority_config_known,
    )
}

pub fn intake_routing_status_json() -> serde_json::Value {
    effective_intake_routing_config().status_json()
}
