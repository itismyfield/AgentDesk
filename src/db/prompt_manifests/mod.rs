mod builder;
mod model;
mod redaction;
mod repository;
mod retention;
mod storage_stats;

#[cfg(test)]
mod tests;

pub use builder::{PromptManifestBuilder, estimate_tokens_from_chars};
pub use model::{PromptContentVisibility, PromptManifest, PromptManifestLayer};
pub use repository::{fetch_prompt_manifest, save_prompt_manifest, spawn_save_prompt_manifest};
pub use retention::{
    PROMPT_MANIFEST_RETENTION_CONFIG_APPLIED_AT, PROMPT_MANIFEST_RETENTION_CONFIG_SOURCE,
    PromptManifestRetentionReport, apply_retention_policy, install_retention_config,
};
pub use storage_stats::{PromptManifestStorageStats, manifest_storage_stats};

#[cfg(test)]
use redaction::sha256_hex;
