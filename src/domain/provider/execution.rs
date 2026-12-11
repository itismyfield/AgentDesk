use super::ProviderCapabilities;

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LegacyDispatchKind {
    Claude,
    Codex,
    StreamJsonCli(StreamJsonDialectId),
    Unsupported(String),
}
