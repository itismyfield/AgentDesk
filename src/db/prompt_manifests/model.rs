use anyhow::{Result, anyhow};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::config::{PromptManifestRetentionConfig, PromptManifestVisibilityKind};

use super::redaction::{
    apply_byte_cap, normalized_opt_owned, redacted_preview, sha256_hex, usize_to_i64,
};

pub(super) fn required<'a>(field: &str, value: &'a str) -> Result<&'a str> {
    let value = value.trim();
    anyhow::ensure!(!value.is_empty(), "prompt manifest {field} is required");
    Ok(value)
}

enum_labels!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum PromptContentVisibility {
        AdkProvided => "adk_provided",
        UserDerived => "user_derived",
    }
    pub fn as_str(self) -> &'static str
);

impl PromptContentVisibility {
    pub fn kind(self) -> PromptManifestVisibilityKind {
        match self {
            Self::AdkProvided => PromptManifestVisibilityKind::AdkProvided,
            Self::UserDerived => PromptManifestVisibilityKind::UserDerived,
        }
    }

    pub(super) fn apply_retention(
        self,
        retention: Option<&PromptManifestRetentionConfig>,
        full_content: &mut Option<String>,
        redacted_preview: &mut Option<String>,
    ) -> bool {
        let body = match self {
            Self::AdkProvided => full_content,
            Self::UserDerived => redacted_preview,
        };
        retention
            .filter(|cfg| cfg.enabled)
            .and_then(|cfg| cfg.cap_for(self.kind()))
            .is_some_and(|cap| apply_byte_cap(body, cap))
    }
}

impl TryFrom<String> for PromptContentVisibility {
    type Error = anyhow::Error;

    fn try_from(value: String) -> Result<Self> {
        match value.trim() {
            "adk_provided" => Ok(Self::AdkProvided),
            "user_derived" => Ok(Self::UserDerived),
            other => Err(anyhow!("unknown prompt content visibility: {other}")),
        }
    }
}

impl std::fmt::Display for PromptContentVisibility {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct PromptManifest {
    pub id: Option<i64>,
    pub created_at: Option<DateTime<Utc>>,
    pub turn_id: String,
    pub channel_id: String,
    pub profile: Option<String>,
    #[serde(default)]
    pub total_input_bytes: i64,
    pub total_input_tokens_est: i64,
    pub layer_count: i64,
    #[sqlx(skip)]
    pub layers: Vec<PromptManifestLayer>,
}

impl PromptManifest {
    pub fn recompute_totals(&mut self) {
        (
            self.total_input_bytes,
            self.total_input_tokens_est,
            self.layer_count,
        ) = self.enabled_totals();
    }

    pub(super) fn enabled_totals(&self) -> (i64, i64, i64) {
        let mut bytes = 0_i64;
        let mut tokens = 0_i64;
        let mut count = 0_i64;
        for layer in self.layers.iter().filter(|layer| layer.enabled) {
            bytes = bytes.saturating_add(layer.original_bytes.max(0));
            tokens = tokens.saturating_add(layer.tokens_est);
            count = count.saturating_add(1);
        }
        (bytes, tokens, count)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct PromptManifestLayer {
    pub id: Option<i64>,
    pub manifest_id: Option<i64>,
    pub layer_name: String,
    pub enabled: bool,
    pub source: Option<String>,
    pub reason: Option<String>,
    pub chars: i64,
    pub tokens_est: i64,
    pub content_sha256: String,
    #[sqlx(try_from = "String")]
    pub content_visibility: PromptContentVisibility,
    pub full_content: Option<String>,
    pub redacted_preview: Option<String>,
    #[serde(default)]
    pub is_truncated: bool,
    pub original_bytes: i64,
}

impl PromptManifestLayer {
    pub fn from_content(
        layer_name: impl Into<String>,
        enabled: bool,
        source: Option<impl Into<String>>,
        reason: Option<impl Into<String>>,
        content_visibility: PromptContentVisibility,
        content: impl Into<String>,
    ) -> Self {
        Self::from_content_with_retention(
            layer_name,
            enabled,
            source,
            reason,
            content_visibility,
            content,
            None,
        )
    }

    pub fn from_content_with_retention(
        layer_name: impl Into<String>,
        enabled: bool,
        source: Option<impl Into<String>>,
        reason: Option<impl Into<String>>,
        content_visibility: PromptContentVisibility,
        content: impl Into<String>,
        retention: Option<&PromptManifestRetentionConfig>,
    ) -> Self {
        let content = content.into();
        let chars = usize_to_i64(content.chars().count());
        let content_sha256 = sha256_hex(&content);
        let original_bytes = usize_to_i64(content.len());

        let (mut full_content, mut redacted_preview) = match content_visibility {
            PromptContentVisibility::AdkProvided => (Some(content), None),
            PromptContentVisibility::UserDerived => (None, redacted_preview(&content)),
        };
        let is_truncated =
            content_visibility.apply_retention(retention, &mut full_content, &mut redacted_preview);

        Self {
            id: None,
            manifest_id: None,
            layer_name: layer_name.into(),
            enabled,
            source: normalized_opt_owned(source.map(Into::into)),
            reason: normalized_opt_owned(reason.map(Into::into)),
            chars,
            tokens_est: chars / 4,
            content_sha256,
            content_visibility,
            full_content,
            redacted_preview,
            is_truncated,
            original_bytes,
        }
    }
}
