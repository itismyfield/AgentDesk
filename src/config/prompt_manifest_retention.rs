use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct PromptManifestRetentionConfig {
    pub enabled: bool,
    pub full_content_days: u32,
    pub per_layer_max_bytes_adk_provided: u64,
    pub per_layer_max_bytes_user_derived: u64,
}

impl Default for PromptManifestRetentionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            full_content_days: 30,
            per_layer_max_bytes_adk_provided: 64 * 1024,
            per_layer_max_bytes_user_derived: 16 * 1024,
        }
    }
}

impl PromptManifestRetentionConfig {
    pub fn cap_for(&self, visibility: PromptManifestVisibilityKind) -> Option<usize> {
        let raw = match visibility {
            PromptManifestVisibilityKind::AdkProvided => self.per_layer_max_bytes_adk_provided,
            PromptManifestVisibilityKind::UserDerived => self.per_layer_max_bytes_user_derived,
        };
        if raw == 0 {
            return None;
        }
        usize::try_from(raw).ok()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptManifestVisibilityKind {
    AdkProvided,
    UserDerived,
}
