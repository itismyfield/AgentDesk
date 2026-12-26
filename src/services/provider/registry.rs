use crate::services::provider_auth::ProviderAuthSpec;

use super::ProviderKind;
pub use crate::domain::provider::{
    ProviderCatalogEntry, ProviderExecutionAdapter, ProviderReadinessAdapter, StreamJsonDialectId,
    public_provider_catalog,
};
use crate::domain::provider::{ProviderDescriptor, provider_catalog};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderRegistryEntry {
    descriptor: &'static ProviderDescriptor,
    pub auth: ProviderAuthSpec,
}

impl std::ops::Deref for ProviderRegistryEntry {
    type Target = ProviderDescriptor;
    fn deref(&self) -> &ProviderDescriptor {
        self.descriptor
    }
}

const CLAUDE_AUTH_PATHS: &[&str] = &["~/.claude/.credentials.json"];
const CLAUDE_AUTH_ENV: &[&str] = &["ANTHROPIC_API_KEY"];
const CLAUDE_AUTH_CHECK: &[&str] = &["claude", "auth", "status"];
const CODEX_AUTH_PATHS: &[&str] = &["~/.codex/auth.json"];
const CODEX_AUTH_ENV: &[&str] = &["OPENAI_API_KEY"];
const CODEX_AUTH_CHECK: &[&str] = &["codex", "login", "status"];
const PROVIDER_REGISTRY: &[ProviderRegistryEntry] = &[
    ProviderRegistryEntry {
        descriptor: &provider_catalog()[0],
        auth: ProviderAuthSpec {
            credential_paths: CLAUDE_AUTH_PATHS,
            env_keys: CLAUDE_AUTH_ENV,
            auth_check_argv: Some(CLAUDE_AUTH_CHECK),
        },
    },
    ProviderRegistryEntry {
        descriptor: &provider_catalog()[1],
        auth: ProviderAuthSpec {
            credential_paths: CODEX_AUTH_PATHS,
            env_keys: CODEX_AUTH_ENV,
            auth_check_argv: Some(CODEX_AUTH_CHECK),
        },
    },
    ProviderRegistryEntry {
        descriptor: &provider_catalog()[2],
        auth: ProviderAuthSpec {
            credential_paths: &[],
            env_keys: &[],
            auth_check_argv: None,
        },
    },
];

pub fn provider_registry() -> &'static [ProviderRegistryEntry] {
    PROVIDER_REGISTRY
}

pub fn supported_provider_ids() -> Vec<&'static str> {
    provider_registry().iter().map(|entry| entry.id).collect()
}

pub fn intern_provider_id(raw: &str) -> Option<&'static str> {
    let normalized = raw.trim().to_ascii_lowercase();
    provider_registry()
        .iter()
        .find(|entry| entry.matches_id_or_alias(&normalized))
        .map(|entry| entry.id)
}

pub(super) fn resolve_kind_runtime_path(kind: &ProviderKind) -> Option<String> {
    match kind {
        ProviderKind::Claude => {
            crate::services::platform::resolve_provider_binary("claude").resolved_path
        }
        ProviderKind::Codex => crate::services::codex::resolve_codex_path(),
        ProviderKind::Antigravity => crate::services::platform::resolve_agy_binary().resolved_path,
        ProviderKind::Unsupported(_) => None,
    }
}
