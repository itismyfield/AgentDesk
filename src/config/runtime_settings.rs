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
    pub work_line_pct: Option<u64>,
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
    #[serde(skip_serializing, deserialize_with = "ignore_retired")]
    pub herdr_turn_enabled: (),
    #[serde(skip_serializing, deserialize_with = "ignore_retired")]
    pub herdr_codex_turn_enabled: (),
    #[serde(rename = "herdr_cancel_enabled", skip_serializing)]
    pub retired_cancel: Option<bool>,
    #[serde(rename = "herdr_terminate_enabled", skip_serializing)]
    pub retired_terminate: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_cancel_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_terminate_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub reset_overrides_on_restart: bool,
}

pub(super) fn read<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<RuntimeSettingsConfig, D::Error> {
    let mut r = RuntimeSettingsConfig::deserialize(input)?;
    let veto = |old: &mut Option<bool>| {
        if old.is_some() {
            warn_retired();
        }
        old.take().filter(|enabled| !enabled)
    };
    r.session_cancel_enabled = r.session_cancel_enabled.or(veto(&mut r.retired_cancel));
    r.session_terminate_enabled = r
        .session_terminate_enabled
        .or(veto(&mut r.retired_terminate));
    Ok(r)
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeMode {
    Tui,
    Retired,
}

impl RuntimeMode {
    fn tui_request(self) -> Option<bool> {
        (self == Self::Tui).then_some(true)
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "tui" | "tui_hosting" | "tui-hosting" => Some(Self::Tui),
            "pipe" | "legacy" | "legacy_prompt" | "legacy-prompt" | "claude-e" | "claude_e" => {
                Some(Self::Retired)
            }
            _ => None,
        }
    }
}

fn provider_runtime_mode_explicit(config: &Config, provider_id: &str) -> Option<bool> {
    provider_setting(config, provider_id, |provider| {
        provider
            .runtime
            .as_deref()
            .and_then(RuntimeMode::parse)
            .and_then(RuntimeMode::tui_request)
    })
}

fn provider_tui_hosting(config: &Config, provider_id: &str) -> bool {
    provider_setting(config, provider_id, |provider| provider.tui_hosting)
        .unwrap_or_else(|| default_provider_tui_hosting(&provider_id.trim().to_ascii_lowercase()))
}

fn provider_setting<T>(
    config: &Config,
    provider_id: &str,
    field: impl Fn(&ProviderConfig) -> Option<T>,
) -> Option<T> {
    let provider_id = provider_id.trim().to_ascii_lowercase();
    let matching = config.providers.iter();
    let matching = matching.filter(|(key, _)| key.trim().to_ascii_lowercase() == provider_id);
    matching.filter_map(|(_, provider)| field(provider)).last()
}

pub(crate) fn channel_runtime_mode_explicit(channel: &AgentChannelConfig) -> Option<bool> {
    channel
        .runtime_mode_raw()
        .as_deref()
        .and_then(|raw| RuntimeMode::parse(raw.trim()))
        .and_then(RuntimeMode::tui_request)
}

pub fn channel_effective_tui_request(
    config: &Config,
    channel: &AgentChannelConfig,
    provider_id: &str,
) -> bool {
    effective_tui_request(
        config,
        provider_id,
        channel_runtime_mode_explicit(channel),
        channel.tui_hosting(),
    )
}

pub(crate) fn effective_tui_request(
    config: &Config,
    provider_id: &str,
    channel_runtime: Option<bool>,
    channel_hosting: Option<bool>,
) -> bool {
    channel_runtime
        .or_else(|| provider_runtime_mode_explicit(config, provider_id))
        .or(channel_hosting)
        .unwrap_or_else(|| provider_tui_hosting(config, provider_id))
}

pub(crate) fn tui_binding_ids(
    config: &Config,
    acp: bool,
) -> impl Iterator<Item = Option<u64>> + '_ {
    let bindings = config.agents.iter().flat_map(|agent| agent.channels.iter());
    bindings
        .filter(move |(provider, channel)| {
            let provider = channel.provider().unwrap_or_else(|| (*provider).to_owned());
            acp && cfg!(unix) && provider.trim().eq_ignore_ascii_case("antigravity")
                || matches!(
                    provider.trim().to_ascii_lowercase().as_str(),
                    "claude" | "codex"
                ) && channel_effective_tui_request(config, channel, &provider)
        })
        .map(|(_, channel)| {
            let id = channel.channel_id()?.parse::<std::num::NonZeroU64>().ok()?;
            Some(id.get())
        })
}
