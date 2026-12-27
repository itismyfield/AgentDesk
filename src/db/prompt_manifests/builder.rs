use anyhow::Result;

#[cfg(test)]
use super::model::PromptContentVisibility;
use super::model::{PromptManifest, PromptManifestLayer, required};
use super::redaction::normalized_opt_owned;

pub struct PromptManifestBuilder {
    turn_id: String,
    channel_id: String,
    profile: Option<String>,
    layers: Vec<PromptManifestLayer>,
}

impl PromptManifestBuilder {
    pub fn new(turn_id: impl Into<String>, channel_id: impl Into<String>) -> Self {
        Self {
            turn_id: turn_id.into(),
            channel_id: channel_id.into(),
            profile: None,
            layers: Vec::new(),
        }
    }

    pub fn profile(mut self, profile: impl Into<String>) -> Self {
        self.profile = normalized_opt_owned(Some(profile.into()));
        self
    }

    pub fn layer(mut self, layer: PromptManifestLayer) -> Self {
        self.layers.push(layer);
        self
    }

    #[cfg(test)]
    pub fn content_layer(
        self,
        layer_name: impl Into<String>,
        enabled: bool,
        source: Option<impl Into<String>>,
        reason: Option<impl Into<String>>,
        content_visibility: PromptContentVisibility,
        content: impl Into<String>,
    ) -> Self {
        self.layer(PromptManifestLayer::from_content(
            layer_name,
            enabled,
            source,
            reason,
            content_visibility,
            content,
        ))
    }

    pub fn build(self) -> Result<PromptManifest> {
        let mut manifest = PromptManifest {
            id: None,
            created_at: None,
            turn_id: required("turn_id", &self.turn_id)?.to_owned(),
            channel_id: required("channel_id", &self.channel_id)?.to_owned(),
            profile: self.profile,
            total_input_bytes: 0,
            total_input_tokens_est: 0,
            layer_count: 0,
            layers: self.layers,
        };
        manifest.recompute_totals();
        Ok(manifest)
    }
}
