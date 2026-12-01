mod capabilities;
mod catalog;
#[cfg(not(feature = "test-support"))]
mod execution;
#[cfg(feature = "test-support")]
pub mod execution;
pub mod naming;
mod public_catalog;
mod value_methods;

pub use capabilities::CODEX_FALLBACK_CONTEXT_WINDOW;
pub use capabilities::{ProviderCapabilities, ProviderDefaultBehavior};
pub use catalog::{
    ProviderDescriptor, derived_counterpart_ids, provider_catalog, retired_provider_id,
};
pub use execution::LegacyDispatchKind;
pub use execution::{
    ProviderCompactionAdapter, ProviderExecutionAdapter, ProviderReadinessAdapter,
    StreamJsonDialectId,
};
pub use public_catalog::{ProviderCatalogEntry, public_provider_catalog};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ProviderKind {
    Claude,
    Codex,
    OpenCode,
    Qwen,
    Grok,
    Antigravity,
    Unsupported(String),
}

impl ProviderKind {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Qwen => "qwen",
            Self::Grok => "grok",
            Self::Antigravity => "antigravity",
            Self::Unsupported(s) => s.as_str(),
        }
    }

    pub fn doctor_check_id(&self) -> &'static str {
        match self {
            Self::Claude => "provider_claude",
            Self::Codex => "provider_codex",
            Self::OpenCode => "provider_opencode",
            Self::Qwen => "provider_qwen",
            Self::Grok => "provider_grok",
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
