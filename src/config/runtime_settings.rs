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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_cancel_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_terminate_enabled: Option<bool>,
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
        provider_setting(self, provider, |config| config.tui_hosting)
            .unwrap_or_else(|| default_provider_tui_hosting(provider))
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

pub(crate) fn channel_runtime_mode_explicit(
    channel: &AgentChannelConfig,
    provider: &str,
) -> Option<bool> {
    channel
        .runtime_mode_raw(provider)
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
        channel_runtime_mode_explicit(channel, provider_id),
        channel.tui_hosting(provider_id),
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
        .unwrap_or_else(|| config.provider_tui_hosting_enabled(provider_id))
}

pub(crate) fn channel_bindings(
    config: &Config,
) -> impl Iterator<Item = (String, u64, &AgentChannelConfig)> {
    let bindings = config.agents.iter().flat_map(|agent| agent.channels.iter());
    bindings.filter_map(|(channel_kind, channel)| {
        let channel_id = channel.channel_id()?.parse::<u64>().ok()?;
        let provider_id = channel
            .provider()
            .unwrap_or_else(|| channel_kind.to_string());
        Some((provider_id.trim().to_ascii_lowercase(), channel_id, channel))
    })
}

pub(crate) fn hosting_requests(config: &Config) -> BTreeMap<String, BTreeMap<Option<u64>, bool>> {
    let mut requests = BTreeMap::<String, BTreeMap<Option<u64>, bool>>::new();
    for key in config.providers.keys() {
        let provider = key.trim().to_ascii_lowercase();
        let default = effective_tui_request(config, &provider, None, None);
        requests.entry(provider).or_default().insert(None, default);
    }
    let mut bindings = BTreeMap::new();
    for (provider, channel, binding) in channel_bindings(config) {
        let (runtime, hosting) = bindings.entry((provider, channel)).or_insert((None, None));
        *runtime = channel_runtime_mode_explicit(binding).or(*runtime);
        *hosting = binding.tui_hosting().or(*hosting);
    }
    for ((provider, channel), (runtime, hosting)) in bindings {
        let enabled = effective_tui_request(config, &provider, runtime, hosting);
        requests
            .entry(provider)
            .or_default()
            .insert(Some(channel), enabled);
    }
    requests
}

pub(crate) fn tui_binding_ids(
    config: &Config,
    acp: bool,
) -> impl Iterator<Item = Option<u64>> + '_ {
    config
        .agents
        .iter()
        .filter(|a| {
            crate::domain::provider::ProviderKind::from_str(&a.provider)
                .is_some_and(|p| p.is_supported())
        })
        .filter_map(move |agent| {
            let channel = agent.channel.as_ref()?;
            let provider = crate::domain::provider::ProviderKind::from_str(&agent.provider)?;
            (acp && cfg!(unix)
                || matches!(provider.as_str(), "claude" | "codex")
                    && channel_effective_tui_request(config, channel, provider.as_str()))
            .then_some(channel)
        })
        .map(|c| c.channel_id()?.parse().ok())
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TuiOConfig {
    pub writer: WriterChannelsConfig,
    pub tool_cards: ToolCardsConfig,
    pub turn: TurnConfig,
    pub alert_channel_id: Option<u64>,
}

impl TuiOConfig {
    pub fn or_default(section: Option<&TuiOConfig>) -> &TuiOConfig {
        static DEFAULT: std::sync::LazyLock<TuiOConfig> =
            std::sync::LazyLock::new(Default::default);
        section.unwrap_or(&DEFAULT)
    }

    pub(crate) fn resolved(&self) -> TuiOConfig {
        let mut resolved = self.clone();
        resolved.writer.all_tui = Some(self.writer.all_tui());
        resolved.writer.late_adopt = Some(self.writer.late_adopt());
        resolved.turn.all_owned = Some(self.turn.all_owned());
        resolved
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolCardLevel {
    Detail,
    Minimal,
    Off,
}

impl From<bool> for ToolCardLevel {
    fn from(enabled: bool) -> Self {
        if enabled { Self::Detail } else { Self::Off }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolCardsConfig {
    pub enabled: bool,
    pub default_level: ToolCardLevel,
    pub default_thinking: bool,
}

impl Default for ToolCardsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            default_level: ToolCardLevel::Detail,
            default_thinking: true,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WriterChannelsConfig {
    pub channels: std::collections::BTreeSet<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub all_tui: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub late_adopt: Option<bool>,
    #[serde(skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub dormant_channels: std::collections::BTreeSet<u64>,
}

impl WriterChannelsConfig {
    pub(crate) fn all_tui(&self) -> bool {
        self.all_tui.unwrap_or(self.channels.is_empty())
    }

    pub fn late_adopt(&self) -> bool {
        self.late_adopt.unwrap_or(true)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TurnConfig {
    pub channels: std::collections::BTreeSet<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub all_owned: Option<bool>,
}

impl TurnConfig {
    pub fn off() -> Self {
        Self {
            channels: std::collections::BTreeSet::new(),
            all_owned: Some(false),
        }
    }

    pub(crate) fn all_owned(&self) -> bool {
        self.all_owned.unwrap_or(self.channels.is_empty())
    }

    pub fn selects_any(&self) -> bool {
        self.all_owned() || !self.channels.is_empty()
    }

    pub fn selects(&self, channel: u64) -> bool {
        channel != 0 && (self.all_owned() || self.channels.contains(&channel))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgyAcpConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_translate_endpoint: Option<String>,
}

impl AgyAcpConfig {
    pub(crate) fn is_default(&self) -> bool {
        !self.enabled && self.thinking_translate_endpoint.is_none()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Site {
    Unassigned,
    #[default]
    Home,
    Foreign {
        home: String,
    },
}

#[derive(Clone, Copy)]
pub struct BootWriter {
    pub late_adopt: bool,
}

pub type BootWriterReader = fn() -> Option<BootWriter>;
