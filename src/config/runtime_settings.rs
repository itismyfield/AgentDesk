use super::*;

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct RuntimeSettingsConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intake_delivery_sweep_dispatched_cutoff_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intake_delivery_sweep_spawned_cutoff_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intake_delivery_sweep_batch_limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_compact_percent_codex: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_compact_window_claude: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_warning_pct: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_danger_pct: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_stale_sec: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_context_recent_pairs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub followup_prompt_ready_timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_owner_pre_key_hold_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_rate_limit_gate_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_rate_limit_gate_danger_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub herdr_turn_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub herdr_codex_turn_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub herdr_cancel_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub herdr_terminate_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub reset_overrides_on_restart: bool,
}

impl RuntimeSettingsConfig {
    pub fn intake_delivery_sweep_settings(&self) -> (u64, u64, i64) {
        (
            self.intake_delivery_sweep_dispatched_cutoff_secs
                .unwrap_or(1800)
                .min(MAX_INTAKE_SWEEP_CUTOFF_SECS),
            self.intake_delivery_sweep_spawned_cutoff_secs
                .unwrap_or(1800)
                .min(MAX_INTAKE_SWEEP_CUTOFF_SECS),
            self.intake_delivery_sweep_batch_limit
                .unwrap_or(200)
                .clamp(1, 500) as i64,
        )
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct ProviderConfig {
    #[serde(default, alias = "tuiHosting", skip_serializing_if = "Option::is_none")]
    pub tui_hosting: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transcript_homes: Vec<String>,
}

pub fn default_provider_tui_hosting(provider: &str) -> bool {
    matches!(
        provider.trim().to_ascii_lowercase().as_str(),
        "claude" | "codex"
    )
}

impl Config {
    pub fn provider_tui_hosting_enabled(&self, provider: &str) -> bool {
        let key = provider.trim().to_ascii_lowercase();
        self.providers
            .get(&key)
            .and_then(|config| config.tui_hosting)
            .unwrap_or_else(|| default_provider_tui_hosting(&key))
    }
}

#[cfg(test)]
mod herdr_terminate_tests {
    use super::*;

    #[test]
    fn m0_terminate_switch_defaults_off_and_round_trips() {
        let absent: RuntimeSettingsConfig = serde_yaml::from_str("{}").unwrap();
        assert_eq!(absent.herdr_terminate_enabled, None);
        assert!(is_default(&absent));
        for value in [false, true] {
            let config: RuntimeSettingsConfig =
                serde_yaml::from_str(&format!("herdr_terminate_enabled: {value}")).unwrap();
            assert_eq!(config.herdr_terminate_enabled, Some(value));
            assert!(!is_default(&config));
            assert_eq!(
                serde_yaml::from_str::<RuntimeSettingsConfig>(
                    &serde_yaml::to_string(&config).unwrap()
                )
                .unwrap(),
                config
            );
        }
    }
}
