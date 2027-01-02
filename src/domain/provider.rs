mod catalog;
mod model;
pub mod naming;
mod value_methods;

pub use catalog::{
    Feature, ModelTiers, ProviderCatalogEntry, ProviderDescriptor, ProviderInput, SessionFeatures,
    SessionFile, SettingMethod, SharedKnowledgePlacement, SkillLayout, TuiSetting,
    derived_counterpart_ids, provider_catalog, public_provider_catalog, retired_provider_id,
    retired_provider_ids,
};

pub use model::{
    CLAUDE_AUTH_CHECK, CODEX_AUTH_CHECK, CODEX_FALLBACK_CONTEXT_WINDOW, ProviderCapabilities,
    ProviderCompactionAdapter, ProviderDefaultBehavior, ProviderExecutionAdapter, ProviderKind,
    ProviderReadinessAdapter, StreamJsonDialectId, provider_auth_check_argv,
};

#[cfg(test)]
mod tests;
