mod catalog;
pub mod naming;
mod value_methods;

pub use catalog::{
    Feature, ProviderCatalogEntry, ProviderDescriptor, SessionFeatures, SessionFile, SettingMethod,
    TuiSetting, derived_counterpart_ids, provider_catalog, public_provider_catalog,
    retired_provider_id, retired_provider_ids,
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

pub const CLAUDE_AUTH_CHECK: &[&str] = &["claude", "auth", "status"];
pub const CODEX_AUTH_CHECK: &[&str] = &["codex", "login", "status"];

pub fn provider_auth_check_argv(binary: &str) -> Option<&'static [&'static str]> {
    match binary {
        "claude" => Some(CLAUDE_AUTH_CHECK),
        "codex" => Some(CODEX_AUTH_CHECK),
        "agy" => Some(&["agy", "login", "--status"]),
        _ => None,
    }
}

pub const CODEX_FALLBACK_CONTEXT_WINDOW: u64 = 272_000;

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
    AgyRecorded,
}

impl ProviderCompactionAdapter {
    #[cfg(any(test, feature = "test-support"))]
    pub const fn provider_id(self) -> &'static str {
        match self {
            Self::ClaudeEnvironment => "claude",
            Self::CodexCli => "codex",
            Self::AgyRecorded => "antigravity",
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

#[cfg(test)]
mod tests;
