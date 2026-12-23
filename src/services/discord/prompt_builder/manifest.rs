//! Prompt manifest construction — assembles `PromptManifest` layers and the
//! channel-context carrier, plus content hashing/preview helpers that feed the
//! persistence hand-off.

use poise::serenity_prelude::ChannelId;
use regex::Regex;
use std::sync::LazyLock;

use super::DispatchProfile;
use super::channel_recent_context::ChannelRecentContextManifestInput;
use crate::db::prompt_manifests::{
    PromptContentVisibility, PromptManifest, PromptManifestBuilder, PromptManifestLayer,
};
use crate::services::discord::settings::RoleBinding;

pub(super) const REDACTED_PREVIEW_MAX_BYTES: usize = 2_000;
pub(super) const CHANNEL_RECENT_CONTEXT_LAYER_NAME: &str = "channel_recent_context";
pub(super) const CHANNEL_RECENT_CONTEXT_LAYER_SOURCE: &str = "session_transcripts.channel_id";
pub(super) const ROLE_PROMPT_LAYER_NAME: &str = "role_prompt";
const ADK_PROMPT_MANIFEST_PREVIEW_MAX_BYTES: usize = 200;

pub(super) fn prompt_manifest_layer(
    layer_name: &str,
    source: &str,
    reason: Option<String>,
    visibility: PromptContentVisibility,
    content: &str,
) -> PromptManifestLayer {
    let enabled = !content.trim().is_empty();
    let mut layer = PromptManifestLayer::from_content(
        layer_name,
        enabled,
        Some(source),
        reason,
        visibility,
        content.to_string(),
    );
    if visibility == PromptContentVisibility::UserDerived {
        layer.redacted_preview = enabled.then(|| redacted_prompt_manifest_preview(content));
        layer.full_content = None;
    } else if !enabled {
        layer.full_content = None;
    }
    layer
}

pub(super) fn channel_recent_context_manifest_layer(
    channel_recent_context: Option<&ChannelRecentContextManifestInput>,
) -> PromptManifestLayer {
    let input = channel_recent_context.filter(|input| !input.rendered_context.trim().is_empty());
    let content = input
        .map(|input| input.rendered_context.as_str())
        .unwrap_or("");
    let mut layer = prompt_manifest_layer(
        CHANNEL_RECENT_CONTEXT_LAYER_NAME,
        CHANNEL_RECENT_CONTEXT_LAYER_SOURCE,
        Some(
            channel_recent_context
                .map(|input| input.audit_reason.clone())
                .unwrap_or_else(|| "not_evaluated;pairs=0".to_string()),
        ),
        PromptContentVisibility::UserDerived,
        content,
    );
    if let Some(input) = input.filter(|input| input.pair_context_offset != 0) {
        let pairs = &content[input.pair_context_offset..];
        layer.redacted_preview =
            (!pairs.is_empty()).then(|| redacted_prompt_manifest_preview(pairs));
    }
    layer
}

#[cfg(test)]
pub(super) fn prompt_manifest_content_sha256(content: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(content.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

pub(super) fn redacted_prompt_manifest_preview(input: &str) -> String {
    static EMAIL_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b[A-Z0-9._%+-]+@[A-Z0-9.-]+\.[A-Z]{2,}\b").expect("valid email regex")
    });

    let redacted = EMAIL_RE.replace_all(input, "[redacted-email]");
    let redacted =
        crate::services::discord::formatting::redact_sensitive_for_placeholder(&redacted);
    truncate_prompt_manifest_preview(&redacted, REDACTED_PREVIEW_MAX_BYTES)
}

pub(super) fn truncate_prompt_manifest_preview(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }

    let mut boundary = max_bytes;
    while boundary > 0 && !input.is_char_boundary(boundary) {
        boundary -= 1;
    }
    let mut truncated = input[..boundary].trim_end().to_string();
    truncated.push_str("\n[... truncated]");
    truncated
}

pub(super) fn role_prompt_manifest_layer(
    binding: &RoleBinding,
    enabled: bool,
    full_content: Option<String>,
) -> PromptManifestLayer {
    let content = full_content.unwrap_or_default();
    let redacted_preview = (!content.trim().is_empty())
        .then(|| truncate_prompt_manifest_preview(&content, ADK_PROMPT_MANIFEST_PREVIEW_MAX_BYTES));
    let mut layer = PromptManifestLayer::from_content(
        ROLE_PROMPT_LAYER_NAME,
        enabled,
        Some(format!("agents/{}.prompt.md", binding.role_id)),
        Some(format!("agent_id={}", binding.role_id)),
        PromptContentVisibility::AdkProvided,
        content,
    );
    layer.redacted_preview = redacted_preview;
    if !enabled {
        layer.full_content = None;
    }
    layer
}

pub(super) fn prompt_manifest_profile(profile: DispatchProfile) -> &'static str {
    match profile {
        DispatchProfile::Full => "full",
        DispatchProfile::Lite => "lite",
        DispatchProfile::ReviewLite => "review_lite",
    }
}

pub(super) fn build_prompt_manifest(
    turn_id: Option<&str>,
    channel_id: ChannelId,
    profile: DispatchProfile,
    layers: Vec<PromptManifestLayer>,
) -> Option<PromptManifest> {
    if layers.is_empty() {
        return None;
    }
    let Some(turn_id) = turn_id else {
        return None;
    };

    let mut builder = PromptManifestBuilder::new(turn_id, channel_id.get().to_string())
        .profile(prompt_manifest_profile(profile));
    for layer in layers {
        builder = builder.layer(layer);
    }

    match builder.build() {
        Ok(manifest) => Some(manifest),
        Err(error) => {
            tracing::warn!("[prompt-manifest] build failed: {error}");
            None
        }
    }
}
