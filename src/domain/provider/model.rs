#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderCapabilities {
    pub binary_name: &'static str,
    pub supports_structured_output: bool,
    pub supports_resume: bool,
    pub supports_attachments: bool,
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
    #[cfg(any(test, feature = "test-support"))]
    SimpleCli {
        resume: bool,
        attachments: bool,
    },
}

#[cfg(any(test, feature = "test-support"))]
const LIMITED_CLI_ID: &str = "limited-cli";

impl ProviderExecutionAdapter {
    pub const fn execution_surface(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::StreamJsonCli(_) => "stream_json_cli",
            #[cfg(any(test, feature = "test-support"))]
            Self::SimpleCli { .. } => "simple_cli",
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub const fn provider_id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::StreamJsonCli(dialect) => dialect.provider_id(),
            Self::SimpleCli { .. } => LIMITED_CLI_ID,
        }
    }

    pub const fn supported_capabilities(self) -> ProviderCapabilities {
        match self {
            Self::Claude | Self::Codex => ProviderCapabilities {
                binary_name: self.execution_surface(),
                supports_structured_output: true,
                supports_resume: true,
                supports_attachments: true,
                supports_tool_stream: true,
            },
            #[cfg(any(test, feature = "test-support"))]
            Self::SimpleCli {
                resume,
                attachments,
            } => ProviderCapabilities {
                binary_name: self.provider_id(),
                supports_structured_output: false,
                supports_resume: resume,
                supports_attachments: attachments,
                supports_tool_stream: false,
            },
            Self::StreamJsonCli(StreamJsonDialectId::Agy) => ProviderCapabilities {
                binary_name: "agy",
                supports_structured_output: false,
                supports_resume: true,
                supports_attachments: true,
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
    #[cfg(any(test, feature = "test-support"))]
    SimpleCli,
}

impl ProviderReadinessAdapter {
    #[cfg(any(test, feature = "test-support"))]
    pub const fn provider_id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::GenericBanner(dialect) => dialect.provider_id(),
            Self::SimpleCli => LIMITED_CLI_ID,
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
