use serde::{Deserialize, Serialize};

use super::{
    CODEX_FALLBACK_CONTEXT_WINDOW, ProviderCapabilities, ProviderCompactionAdapter,
    ProviderDefaultBehavior, ProviderExecutionAdapter, ProviderKind, ProviderReadinessAdapter,
    StreamJsonDialectId,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderDescriptor {
    pub id: &'static str,
    pub aliases: &'static [&'static str],
    pub display_name: &'static str,
    pub cli_init_label: &'static str,
    pub channel_suffix: Option<&'static str>,
    pub default_channel_provider: bool,
    pub capabilities: ProviderCapabilities,
    pub execution_adapter: ProviderExecutionAdapter,
    pub compaction_adapter: ProviderCompactionAdapter,
    pub readiness_adapter: ProviderReadinessAdapter,
    pub default_behavior: ProviderDefaultBehavior,
    pub default_context_window: u64,
    pub context_window_known: bool,
    pub supports_restricted_tool_policy: bool,
    pub supports_tui_hosting: bool,
    pub system_prompt_transport: &'static str,
    pub managed_tmux_backend: bool,
}

pub const fn provider_catalog() -> &'static [ProviderDescriptor] {
    PROVIDER_CATALOG
}

/// Removed provider ids that old configs may still name; they never resolve to a provider.
const RETIRED_PROVIDER_IDS: &[&str] = &["gemini", "grok", "opencode", "qwen"];

pub fn retired_provider_ids() -> &'static [&'static str] {
    RETIRED_PROVIDER_IDS
}

pub fn retired_provider_id(raw: &str) -> Option<&'static str> {
    let normalized = raw.trim().to_ascii_lowercase();
    RETIRED_PROVIDER_IDS
        .iter()
        .copied()
        .find(|id| *id == normalized)
}

// Keep the historical first choice, then sort the remaining catalog IDs.
const FROZEN_FIRST_COUNTERPART: &[(&str, &str)] = &[
    ("claude", "codex"),
    ("codex", "claude"),
    ("antigravity", "codex"),
];

pub fn derived_counterpart_ids(provider_id: &str) -> Vec<&'static str> {
    let first = FROZEN_FIRST_COUNTERPART
        .iter()
        .find(|(id, _)| *id == provider_id)
        .map(|(_, first)| *first);
    let mut rest: Vec<&'static str> = provider_catalog()
        .iter()
        .map(|entry| entry.id)
        .filter(|id| *id != provider_id && Some(*id) != first)
        .collect();
    rest.sort_unstable();
    match first {
        Some(first) => std::iter::once(first).chain(rest).collect(),
        None => rest,
    }
}

impl ProviderDescriptor {
    pub fn matches_id_or_alias(&self, normalized: &str) -> bool {
        self.id == normalized || self.aliases.contains(&normalized)
    }

    pub fn kind(&self) -> Option<ProviderKind> {
        Some(match self.id {
            "claude" => ProviderKind::Claude,
            "codex" => ProviderKind::Codex,
            "antigravity" => ProviderKind::Antigravity,
            _ => return None,
        })
    }
}

const PROVIDER_CATALOG: &[ProviderDescriptor] = &[
    ProviderDescriptor {
        id: "claude",
        aliases: &[],
        display_name: "Claude",
        cli_init_label: "claude (Anthropic)",
        channel_suffix: Some("-cc"),
        default_channel_provider: true,
        capabilities: ProviderExecutionAdapter::Claude.supported_capabilities(),
        execution_adapter: ProviderExecutionAdapter::Claude,
        compaction_adapter: ProviderCompactionAdapter::ClaudeEnvironment,
        readiness_adapter: ProviderReadinessAdapter::Claude,
        default_behavior: ProviderDefaultBehavior {
            resume_without_reset: true,
            runtime_model: None,
            source_label: "Claude provider default",
        },
        default_context_window: 1_000_000,
        context_window_known: true,
        supports_restricted_tool_policy: true,
        supports_tui_hosting: true,
        system_prompt_transport: "native",
        managed_tmux_backend: true,
    },
    ProviderDescriptor {
        id: "codex",
        aliases: &[],
        display_name: "Codex",
        cli_init_label: "codex (OpenAI)",
        channel_suffix: Some("-cdx"),
        default_channel_provider: false,
        capabilities: ProviderExecutionAdapter::Codex.supported_capabilities(),
        execution_adapter: ProviderExecutionAdapter::Codex,
        compaction_adapter: ProviderCompactionAdapter::CodexCli,
        readiness_adapter: ProviderReadinessAdapter::Codex,
        default_behavior: ProviderDefaultBehavior {
            resume_without_reset: true,
            runtime_model: None,
            source_label: "provider default",
        },
        default_context_window: CODEX_FALLBACK_CONTEXT_WINDOW,
        context_window_known: true,
        supports_restricted_tool_policy: true,
        supports_tui_hosting: true,
        system_prompt_transport: "native",
        managed_tmux_backend: true,
    },
    ProviderDescriptor {
        id: "antigravity",
        aliases: &["agy"],
        display_name: "Antigravity",
        cli_init_label: "antigravity (agy)",
        channel_suffix: Some("-ag"),
        default_channel_provider: false,
        capabilities: ProviderExecutionAdapter::StreamJsonCli(StreamJsonDialectId::Agy)
            .supported_capabilities(),
        execution_adapter: ProviderExecutionAdapter::StreamJsonCli(StreamJsonDialectId::Agy),
        compaction_adapter: ProviderCompactionAdapter::StreamJsonDisabled(StreamJsonDialectId::Agy),
        readiness_adapter: ProviderReadinessAdapter::GenericBanner(StreamJsonDialectId::Agy),
        default_behavior: ProviderDefaultBehavior {
            resume_without_reset: true,
            runtime_model: None,
            source_label: "provider default",
        },
        default_context_window: 0,
        context_window_known: false,
        supports_restricted_tool_policy: false,
        supports_tui_hosting: false,
        system_prompt_transport: "envelope",
        managed_tmux_backend: false,
    },
];

/// Public, non-secret projection of the canonical provider registry.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ProviderCatalogEntry {
    pub id: String,
    pub display_name: String,
    pub channel_suffix: Option<String>,
    pub binary_name: String,
    pub execution_surface: String,
    pub supports_resume: bool,
    pub supports_structured_output: bool,
    pub supports_tool_stream: bool,
    pub supports_restricted_tool_policy: bool,
    pub supports_tui_hosting: bool,
    pub system_prompt_transport: String,
    pub context_window_tokens: Option<u64>,
}

impl ProviderCatalogEntry {
    fn from_descriptor(entry: &ProviderDescriptor) -> Self {
        Self {
            id: entry.id.to_string(),
            display_name: entry.display_name.to_string(),
            channel_suffix: entry.channel_suffix.map(str::to_string),
            binary_name: entry.capabilities.binary_name.to_string(),
            execution_surface: entry.execution_adapter.execution_surface().to_string(),
            supports_resume: entry.capabilities.supports_resume,
            supports_structured_output: entry.capabilities.supports_structured_output,
            supports_tool_stream: entry.capabilities.supports_tool_stream,
            supports_restricted_tool_policy: entry.supports_restricted_tool_policy,
            supports_tui_hosting: entry.supports_tui_hosting,
            system_prompt_transport: entry.system_prompt_transport.to_string(),
            context_window_tokens: entry
                .context_window_known
                .then_some(entry.default_context_window),
        }
    }
}

pub fn public_provider_catalog() -> Vec<ProviderCatalogEntry> {
    provider_catalog()
        .iter()
        .map(ProviderCatalogEntry::from_descriptor)
        .collect()
}
