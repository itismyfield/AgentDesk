mod catalog;
mod model;
pub mod naming;
mod value_methods;

pub use catalog::{
    CODEX_DEVELOPER_INSTRUCTIONS_SUFFIX, ChoicePromptSpec, CuratedModelAlias, EFFORT_LEVELS,
    EffortSpec, Feature, LaunchContextFallback, ModelCatalogSource, ModelTiers,
    ProviderCatalogEntry, ProviderDescriptor, ProviderInput, QuotaScope, SessionFeatures,
    SessionFile, SettingMethod, SharedKnowledgePlacement, SkillInvocation, SkillLayout, TuiSetting,
    compose_developer_instructions, curated_model_aliases_for_source, default_channel_provider,
    derived_counterpart_ids, descriptor_by_canonical_id, provider_auth_check_argv,
    provider_catalog, provider_for_channel_suffix, public_provider_catalog, retired_provider_id,
    retired_provider_ids,
};

pub use model::{
    CLAUDE_AUTH_CHECK, CODEX_AUTH_CHECK, CODEX_FALLBACK_CONTEXT_WINDOW, ProviderCapabilities,
    ProviderCompactionAdapter, ProviderDefaultBehavior, ProviderExecutionAdapter, ProviderKind,
    ProviderReadinessAdapter, StreamJsonDialectId,
};

#[cfg(test)]
mod tests;
