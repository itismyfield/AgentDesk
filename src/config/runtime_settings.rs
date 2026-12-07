//! Runtime-adjustable operational settings and their default/empty contract.
use super::*;

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct RuntimeSettingsConfig {
    #[serde(default, skip_serializing_if = "is_legacy_execution_identity_mode")]
    pub execution_identity_mode: ExecutionIdentityMode,
    #[serde(default, skip_serializing_if = "is_legacy_publication_permit_mode")]
    pub publication_permit_mode: PublicationPermitMode,
    #[serde(default, skip_serializing_if = "is_structural_relay_verdict_source")]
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
    pub requested_timeout_min: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_progress_stale_min: Option<u64>,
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
    pub max_retries: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_entry_retries: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_dispatched_grace_min: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_dispatched_terminal_statuses: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_dispatched_recover_null_dispatch: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_dispatched_recover_missing_dispatch: Option<bool>,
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
    #[serde(default, skip_serializing_if = "is_false")]
    pub reset_overrides_on_restart: bool,
}

impl RuntimeSettingsConfig {
    pub fn is_empty(&self) -> bool {
        self.execution_identity_mode == ExecutionIdentityMode::Legacy
            && self.publication_permit_mode == PublicationPermitMode::Legacy
            && self.relay_verdict_source == RelayVerdictSource::Structural
            && self.intake_delivery_sweep_dispatched_cutoff_secs.is_none()
            && self.intake_delivery_sweep_spawned_cutoff_secs.is_none()
            && self.intake_delivery_sweep_batch_limit.is_none()
            && self.requested_timeout_min.is_none()
            && self.in_progress_stale_min.is_none()
            && self.context_compact_percent.is_none()
            && self.transcript_rotation_soft_bytes.is_none()
            && self.context_compact_percent_codex.is_none()
            && self.context_compact_percent_claude.is_none()
            && self.context_compact_window_claude.is_none()
            && self.context_compact_lower_bound_tokens.is_none()
            && self.max_retries.is_none()
            && self.max_entry_retries.is_none()
            && self.stale_dispatched_grace_min.is_none()
            && self.stale_dispatched_terminal_statuses.is_none()
            && self.stale_dispatched_recover_null_dispatch.is_none()
            && self.stale_dispatched_recover_missing_dispatch.is_none()
            && self.rate_limit_warning_pct.is_none()
            && self.rate_limit_danger_pct.is_none()
            && self.rate_limit_stale_sec.is_none()
            && self.session_context_recent_pairs.is_none()
            && self.stream_json_startup_output_timeout_secs.is_none()
            && self.followup_prompt_ready_timeout_secs.is_none()
            && self.queue_owner_pre_key_hold_enabled.is_none()
            && self.tui_hook_buffer_ttl_secs.is_none()
            && self.tui_unclaimed_stop_delay_ms.is_none()
            && self.dispatch_rate_limit_gate_enabled.is_none()
            && self.dispatch_rate_limit_gate_danger_pct.is_none()
            && self.herdr_turn_enabled.is_none()
            && self.herdr_codex_turn_enabled.is_none()
            && self.herdr_cancel_enabled.is_none()
            && self.herdr_terminate_enabled.is_none()
            && !self.reset_overrides_on_restart
    }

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

/// Rollout stage for the #5071 T3 execution-identity fence.
///
/// The read model behind this switch
/// (`services::discord::tmux::execution_identity::SessionIncarnationRef`) only reads
/// the per-spawn `.spawn_nonce` marker that provider spawns already write; no
/// mode introduces a durable row, a new marker, or a new file format. T3-A0
/// landed that model with no destructive consumer; T3-A1 converted the call
/// sites, so the modes are no longer behaviourally identical — `Enforce` now
/// refuses at the two automatic watcher-registry CAS removals described on that
/// variant.
///
/// This switch does not restore anything T3-A1 deleted. The two #5067 in-flight
/// emission fences are gone in every mode; only a revert of that PR brings them
/// back.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionIdentityMode {
    /// Never consult the spawn nonce for a deny decision and do not count
    /// observations — and, since #5399, never read the marker either. Both
    /// reads a fenced call site would make are skipped here: the up-front
    /// `WatcherIdentityFence` capture and the re-read inside the registry lock.
    /// So this mode reproduces the pre-A1 destructive outcome at the pre-A1
    /// marker-file I/O cost, which is none. The pre-existing `(session,
    /// output_path, cancel pointer)` registry CAS is untouched.
    #[default]
    Legacy,
    /// Legacy behaviour plus captured-vs-current nonce counters and logs, and a
    /// log whenever the pinned owner channel or output path no longer equals the
    /// live one. Still never denies.
    Observe,
    /// Refuse the two automatic watcher-registry removals T3-A1 converted — the
    /// relay-recovery dead-frontier cancel and the TUI stale-FOREIGN demote —
    /// unless every pinned VALUE still equals the live one (owner channel,
    /// session name, output path, and `Arc::ptr_eq` on the cancel pointer) AND
    /// the captured `Some(nonce)` equals the marker re-read inside the registry
    /// lock. Absent and mismatched nonces are both a deny, so on a platform with
    /// no tmux marker store at all this mode refuses both paths unconditionally.
    ///
    /// Equal values are all this establishes. The registry keeps no incarnation
    /// counter, so this mode cannot tell a row that never moved from one that was
    /// replaced and then re-admitted with every pinned value restored; see
    /// `services::discord::tmux_watcher_registry::WatcherIdentityFence` for that
    /// declared limit.
    ///
    /// Nothing else changes: operator/CLI resets, tmux and process kills, and
    /// every registry removal T3 did not convert are out of scope, and refusing
    /// is the only thing this mode does.
    Enforce,
}

impl ExecutionIdentityMode {
    /// Both post-`Legacy` modes count the comparison outcome; counting is not a
    /// decision, so `Enforce` shares the observation path rather than replacing
    /// it.
    pub const fn records_identity_observations(self) -> bool {
        match self {
            Self::Legacy => false,
            Self::Observe | Self::Enforce => true,
        }
    }

    /// Only `Enforce` may turn a non-matching observation into a refusal, and
    /// only at the call sites T3-A1 converted. Two consumers read this: the
    /// nonce deny predicate `destruction_permitted_under_identity` in
    /// `services::discord::tmux::execution_identity` (with a shim of the same name in
    /// `tmux_watcher_registry` for platforms that host no tmux marker), and the
    /// pinned-binding conjunct on `tmux_watcher_registry`'s identity-fenced
    /// registry view.
    pub const fn denies_on_incarnation_mismatch(self) -> bool {
        match self {
            Self::Legacy | Self::Observe => false,
            Self::Enforce => true,
        }
    }

    /// Whether the `.spawn_nonce` marker is worth reading at all: a mode that
    /// neither counts the comparison nor refuses on it has nothing to do with
    /// the answer, so #5399 skips the read instead of discarding its result.
    ///
    /// Derived from the two predicates above rather than matching `Legacy`, so
    /// a future mode that starts consuming the comparison keeps its read
    /// without editing this.
    pub const fn consults_spawn_nonce(self) -> bool {
        self.records_identity_observations() || self.denies_on_incarnation_mismatch()
    }
}

fn is_legacy_execution_identity_mode(mode: &ExecutionIdentityMode) -> bool {
    *mode == ExecutionIdentityMode::Legacy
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

fn is_legacy_publication_permit_mode(mode: &PublicationPermitMode) -> bool {
    *mode == PublicationPermitMode::Legacy
}

/// Which verdict the relay health surface treats as authoritative — #5071 T4-B6
/// (4987 §5.1).
///
/// The composed verdict `worst(ReachabilityVerdict, ExternalRelayVerdict)` is
/// produced in both modes; this switch only decides whether it is allowed to
/// change the reported health polarity. Rolling back to `Structural` therefore
/// stops the composition from being consulted for polarity, but does not
/// un-land the composition, the sidecar reader, or the durable ledger.
///
/// No mode gives the reachability tier a destructive capability: 4987 §7.1 /
/// I15 keeps turn cancel, tmux/process kill, registry removal, and mailbox
/// force-clean out of every reachability-derived path in both modes. See
/// `services::discord::relay_recovery::destructive_warrant_bind`.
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

fn is_structural_relay_verdict_source(source: &RelayVerdictSource) -> bool {
    *source == RelayVerdictSource::Structural
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct ProviderConfig {
    #[serde(default, alias = "tuiHosting", skip_serializing_if = "Option::is_none")]
    pub tui_hosting: Option<bool>,
    /// `pipe` or `tui` overrides `tui_hosting`; unknown values use legacy derivation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    /// Extra Claude config homes that `/resume` may copy a transcript from into the active home.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transcript_homes: Vec<String>,
}

pub fn default_provider_tui_hosting(provider: &str) -> bool {
    provider.trim().eq_ignore_ascii_case("claude")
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
        assert!(absent.is_empty());
        for value in [false, true] {
            let config: RuntimeSettingsConfig =
                serde_yaml::from_str(&format!("herdr_terminate_enabled: {value}")).unwrap();
            assert_eq!(config.herdr_terminate_enabled, Some(value));
            assert!(!config.is_empty());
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
