mod catalog;
pub mod naming;

pub use catalog::{
    ProviderCatalogEntry, ProviderDescriptor, derived_counterpart_ids, provider_catalog,
    public_provider_catalog, retired_provider_id, retired_provider_ids,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderCapabilities {
    pub binary_name: &'static str,
    pub supports_structured_output: bool,
    pub supports_resume: bool,
    pub supports_tool_stream: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderDefaultBehavior {
    pub resume_without_reset: bool,
    pub runtime_model: Option<&'static str>,
    pub source_label: &'static str,
}

/// Last-resort Codex context window when the adapter cannot use its cache.
pub const CODEX_FALLBACK_CONTEXT_WINDOW: u64 = 272_000;

/// Wire-format dialect used by providers whose CLI emits line-delimited JSON.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamJsonDialectId {
    Agy,
}

impl StreamJsonDialectId {
    #[cfg(any(test, feature = "test-support"))]
    pub const fn provider_id(self) -> &'static str {
        match self {
            Self::Agy => "antigravity",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderExecutionAdapter {
    Claude,
    Codex,
    StreamJsonCli(StreamJsonDialectId),
}

impl ProviderExecutionAdapter {
    pub const fn execution_surface(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::StreamJsonCli(_) => "stream_json_cli",
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub const fn provider_id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::StreamJsonCli(dialect) => dialect.provider_id(),
        }
    }

    pub const fn supported_capabilities(self) -> ProviderCapabilities {
        match self {
            Self::Claude => ProviderCapabilities {
                binary_name: "claude",
                supports_structured_output: true,
                supports_resume: true,
                supports_tool_stream: true,
            },
            Self::Codex => ProviderCapabilities {
                binary_name: "codex",
                supports_structured_output: true,
                supports_resume: true,
                supports_tool_stream: true,
            },
            Self::StreamJsonCli(StreamJsonDialectId::Agy) => ProviderCapabilities {
                binary_name: "agy",
                supports_structured_output: false,
                supports_resume: true,
                supports_tool_stream: false,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderCompactionAdapter {
    ClaudeEnvironment,
    CodexCli,
    StreamJsonDisabled(StreamJsonDialectId),
}

impl ProviderCompactionAdapter {
    #[cfg(any(test, feature = "test-support"))]
    pub const fn provider_id(self) -> &'static str {
        match self {
            Self::ClaudeEnvironment => "claude",
            Self::CodexCli => "codex",
            Self::StreamJsonDisabled(dialect) => dialect.provider_id(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderReadinessAdapter {
    Claude,
    Codex,
    GenericBanner(StreamJsonDialectId),
}

impl ProviderReadinessAdapter {
    #[cfg(any(test, feature = "test-support"))]
    pub const fn provider_id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::GenericBanner(dialect) => dialect.provider_id(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ProviderKind {
    Claude,
    Codex,
    Antigravity,
    Unsupported(String),
}

impl ProviderKind {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
            Self::Unsupported(s) => s.as_str(),
        }
    }

    pub fn doctor_check_id(&self) -> &'static str {
        match self {
            Self::Claude => "provider_claude",
            Self::Codex => "provider_codex",
            Self::Antigravity => "provider_antigravity",
            Self::Unsupported(_) => "provider_unsupported",
        }
    }

    pub fn is_supported(&self) -> bool {
        !matches!(self, Self::Unsupported(_))
    }
}

impl ProviderKind {
    fn catalog_entry(&self) -> Option<&'static ProviderDescriptor> {
        provider_catalog()
            .iter()
            .find(|entry| entry.id == self.as_str() && !matches!(self, Self::Unsupported(_)))
    }

    pub fn display_name(&self) -> &str {
        self.catalog_entry()
            .map(|entry| entry.display_name)
            .unwrap_or_else(|| match self {
                Self::Unsupported(s) => s.as_str(),
                _ => self.as_str(),
            })
    }

    pub fn preferred_counterparts(&self) -> Vec<Self> {
        if self.catalog_entry().is_none() {
            return Vec::new();
        }
        derived_counterpart_ids(self.as_str())
            .into_iter()
            .filter_map(Self::from_str)
            .collect()
    }

    pub fn counterpart(&self) -> Self {
        self.preferred_counterparts()
            .into_iter()
            .next()
            .unwrap_or_else(|| self.clone())
    }

    pub fn capabilities(&self) -> Option<ProviderCapabilities> {
        self.catalog_entry().map(|entry| entry.capabilities)
    }

    pub fn execution_adapter(&self) -> Option<ProviderExecutionAdapter> {
        self.catalog_entry().map(|entry| entry.execution_adapter)
    }

    #[cfg(test)]
    pub fn stream_json_dialect(&self) -> Option<StreamJsonDialectId> {
        match self.execution_adapter()? {
            ProviderExecutionAdapter::StreamJsonCli(dialect) => Some(dialect),
            _ => None,
        }
    }

    pub fn compaction_adapter(&self) -> Option<ProviderCompactionAdapter> {
        self.catalog_entry().map(|entry| entry.compaction_adapter)
    }

    pub fn readiness_adapter(&self) -> Option<ProviderReadinessAdapter> {
        self.catalog_entry().map(|entry| entry.readiness_adapter)
    }

    /// Provider-specific behavior when AgentDesk clears its explicit model
    /// override and falls through to the provider-managed default path.
    pub fn default_model_behavior(&self) -> ProviderDefaultBehavior {
        self.catalog_entry()
            .map(|entry| entry.default_behavior)
            .unwrap_or(ProviderDefaultBehavior {
                resume_without_reset: true,
                runtime_model: None,
                source_label: "provider default",
            })
    }

    /// Parse a known provider string. Returns None for unknown providers.
    pub fn from_str(raw: &str) -> Option<Self> {
        let normalized = raw.trim().to_ascii_lowercase();
        provider_catalog()
            .iter()
            .find(|entry| entry.matches_id_or_alias(&normalized))
            .and_then(ProviderDescriptor::kind)
    }

    pub fn cli_init_labels() -> Vec<&'static str> {
        provider_catalog()
            .iter()
            .map(|entry| entry.cli_init_label)
            .collect()
    }

    #[cfg(test)]
    pub fn cli_init_label(&self) -> &'static str {
        self.catalog_entry()
            .map(|entry| entry.cli_init_label)
            .unwrap_or("claude")
    }

    pub fn provider_for_cli_init_index(index: usize) -> Option<Self> {
        provider_catalog()
            .get(index)
            .and_then(|entry| Self::from_str(entry.id))
    }

    /// A known provider, or `Unsupported` keeping a removed provider's id so a stored value
    /// never reads as another provider; `None` for any other value.
    pub fn from_str_or_retired(raw: &str) -> Option<Self> {
        Self::from_str(raw)
            .or_else(|| retired_provider_id(raw).map(|id| Self::Unsupported(id.to_string())))
    }

    /// Parse a provider string, returning Unsupported for unknown providers.
    pub fn from_str_or_unsupported(raw: &str) -> Self {
        Self::from_str(raw).unwrap_or_else(|| Self::Unsupported(raw.trim().to_string()))
    }

    /// Default context window size in tokens for this provider.
    pub fn default_context_window(&self) -> u64 {
        self.catalog_entry()
            .map(|entry| entry.default_context_window)
            .unwrap_or(200_000)
    }

    /// Returns Codex-specific CLI config overrides for auto-compact.
    /// Codex uses model_auto_compact_token_limit (absolute token count).
    pub fn compact_cli_config(&self, percent: u64, context_window: u64) -> Vec<(String, String)> {
        let Some(adapter) = self.compaction_adapter() else {
            return Vec::new();
        };
        match adapter {
            ProviderCompactionAdapter::CodexCli => {
                let token_limit = context_window * percent / 100;
                vec![(
                    "model_auto_compact_token_limit".to_string(),
                    token_limit.to_string(),
                )]
            }
            ProviderCompactionAdapter::ClaudeEnvironment
            | ProviderCompactionAdapter::StreamJsonDisabled(_) => Vec::new(),
        }
    }

    /// Returns true when this provider can own a reusable local tmux/process
    /// session that AgentDesk may need to clear or pre-seed in inflight state.
    pub fn uses_managed_tmux_backend(&self) -> bool {
        self.catalog_entry()
            .map(|entry| entry.managed_tmux_backend)
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests;
