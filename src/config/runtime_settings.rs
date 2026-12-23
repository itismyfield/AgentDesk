//! Runtime-adjustable operational settings and their default/empty contract.
use super::*;

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct RuntimeSettingsConfig {
    #[serde(default, skip_serializing_if = "is_default")]
    pub publication_permit_mode: PublicationPermitMode,
    #[serde(default, skip_serializing_if = "is_default")]
    pub relay_verdict_source: RelayVerdictSource,
    /// Heartbeat-absence TTL for stale dispatched debt; unset defaults to 1800 seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intake_delivery_sweep_dispatched_cutoff_secs: Option<u64>,
    /// Heartbeat-absence TTL for stale spawned debt; defaults to 1800s because queued forwarding can stay spawned for a full turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intake_delivery_sweep_spawned_cutoff_secs: Option<u64>,
    /// Per-state sweep batch limit; unset defaults to 200 and values clamp to 1..=500.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intake_delivery_sweep_batch_limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_compact_percent: Option<u64>,
    /// Minimum transcript size for rotation; absence disables the rotation endpoints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_rotation_soft_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_compact_percent_codex: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_compact_percent_claude: Option<u64>,
    /// YAML-only Claude TUI window. Unset exports nothing; all set values,
    /// including zero, clamp to 100_000..=1_000_000 at launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_compact_window_claude: Option<u64>,
    /// Provider-neutral minimum token occupancy for requesting context compaction.
    /// Unset uses the live consumer default (currently 300_000 tokens for Claude).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_compact_lower_bound_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_warning_pct: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_danger_pct: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_stale_sec: Option<u64>,
    /// Completed same-channel pairs supplied to fresh sessions.
    /// Read live per turn; defaults to 3, zero disables, maximum 10.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_context_recent_pairs: Option<u64>,
    /// First non-empty stdout deadline for Antigravity, read live per launch.
    /// Unset/zero uses 60s; maximum 24h. A caller-supplied zero timeout
    /// still uses the separate 90s unset handshake.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_json_startup_output_timeout_secs: Option<u64>,
    /// Live follow-up readiness timeout; unset/zero defaults to 45s.
    /// Claude additionally caps busy-turn waits at 900s; Codex does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub followup_prompt_ready_timeout_secs: Option<u64>,
    /// Internal staged rollout gate for queue-owner pre-key holds; unset defaults off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_owner_pre_key_hold_enabled: Option<bool>,
    /// Buffered hook TTL; unset/zero uses 30s. Expired hooks are not replayed.
    /// Captured on first GLOBAL access; changes require a process restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tui_hook_buffer_ttl_secs: Option<u64>,
    /// Diagnostic-only unclaimed Stop delay; unset/zero uses 2000ms.
    /// Does not sync/finalize. Captured on first GLOBAL access; restart required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tui_unclaimed_stop_delay_ms: Option<u64>,
    /// Live dispatch pressure gate; defaults on. Entries remain pending
    /// until provider utilization clears the threshold. False bypasses the gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_rate_limit_gate_enabled: Option<bool>,
    /// Live dispatch-only utilization threshold; defaults to 100.
    /// Independent of rate_limit_danger_pct used by dashboard coloring.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_rate_limit_gate_danger_pct: Option<u8>,
    /// Live switch for Claude turns on a Herdr-configured channel; unset or false keeps refusing
    /// them before any pane I/O.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub herdr_turn_enabled: Option<bool>,
    /// The same switch for Codex turns on a Herdr-configured channel; unset or false refuses them
    /// as an unsupported provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub herdr_codex_turn_enabled: Option<bool>,
    /// Requested Herdr Escape switch; delivery stays disabled until terminal settlement is available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub herdr_cancel_enabled: Option<bool>,
    /// Live operator pane-close switch; unset or false sends no close.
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

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PublicationPermitMode {
    #[default]
    Legacy,
    /// The retired `enforce` name only ever recorded telemetry, so it still loads as Observe.
    #[serde(alias = "enforce")]
    Observe,
}

impl PublicationPermitMode {
    pub const fn records_publication_observations(self) -> bool {
        match self {
            Self::Legacy => false,
            Self::Observe => true,
        }
    }
}

/// Which verdict the relay health surface treats as authoritative — #5071 T4-B6
/// (4987 §5.1).
///
/// The composed verdict `worst(ReachabilityVerdict, ExternalRelayVerdict)` is
/// produced in both modes; this switch only decides whether it is allowed to
/// change the reported health polarity. Rolling back to `Structural` therefore
/// stops the composition from being consulted for polarity, but does not
/// un-land the composition, the sidecar reader, or the durable ledger.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RelayVerdictSource {
    /// Only the pre-existing structural signals set the health polarity. The
    /// composed verdict is still computed and published on the detail surface,
    /// where it can be compared against the structural answer before the
    /// switch is moved.
    #[default]
    Structural,
    /// The composed verdict sets the polarity too: a composed verdict other
    /// than `Reachable` denies GREEN for that channel's detail entry, on the
    /// 4987 §4.1 rule that an unobservable or uncovered relay is not a healthy
    /// one. It adds a degraded reason and worsens the reported status; it does
    /// not lift a status the structural signals already worsened, and it does
    /// not reach `Unhealthy` on its own.
    Composite,
}

impl RelayVerdictSource {
    /// Whether the composed verdict may change the reported health polarity.
    /// `Structural` publishes the same composed value without letting it
    /// decide anything.
    pub const fn governs_health_polarity(self) -> bool {
        match self {
            Self::Structural => false,
            Self::Composite => true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct ProviderConfig {
    #[serde(default, alias = "tuiHosting", skip_serializing_if = "Option::is_none")]
    pub tui_hosting: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    /// Extra Claude config homes that `/resume` may copy a transcript from into the active home.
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
