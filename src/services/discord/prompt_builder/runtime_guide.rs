use std::sync::LazyLock;

use poise::serenity_prelude::ChannelId;
use regex::{Captures, Regex};

use super::SharedPromptProfile;
use super::manifest::{prompt_manifest_layer, redacted_prompt_manifest_preview};
use crate::db::prompt_manifests::{PromptContentVisibility, PromptManifestLayer};
use crate::services::discord::settings::read_profile_prompt;
use crate::utils::discord::discord_token_hash;

const GUIDE_PATH: &str = "prompts/agentdesk-runtime-guide.md";

/// Render registered session values in a single pass. Keep unknown names literal.
fn bind_template(template: &str, view_model: &[(&str, &str)]) -> String {
    static BINDING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\{\{([A-Za-z0-9_.]+)\}\}").expect("valid prompt binding regex")
    });
    BINDING
        .replace_all(template, |captures: &Captures<'_>| {
            view_model
                .iter()
                .find(|(name, _)| *name == &captures[1])
                .map_or_else(|| captures[0].to_owned(), |(_, value)| (*value).to_owned())
        })
        .into_owned()
}

pub(super) fn append(
    system_prompt: &mut String,
    manifest_layers: &mut Vec<PromptManifestLayer>,
    profile: SharedPromptProfile,
    channel_id: ChannelId,
    token: &str,
) {
    let Some(root) = crate::config::runtime_root() else {
        return;
    };
    let channel_id = channel_id.get().to_string();
    let sendfile_key = discord_token_hash(token);
    let view_model = [
        ("channel_id", channel_id.as_str()),
        ("sendfile_key", sendfile_key.as_str()),
    ];
    let profile = profile.as_str();
    let Some(body) = read_profile_prompt(&root.join(GUIDE_PATH), profile, |section| {
        bind_template(&section, &view_model)
    }) else {
        return;
    };

    let section = format!("[AgentDesk Runtime Guide]\n{body}");
    system_prompt.push_str("\n\n");
    system_prompt.push_str(&section);
    let mut layer = prompt_manifest_layer(
        "agentdesk_runtime_guide",
        GUIDE_PATH,
        Some(format!("profile={profile}")),
        PromptContentVisibility::UserDerived,
        &section,
    );
    // Keep the hash for the exact rendered text and mask the key before clipping the preview.
    layer.redacted_preview = Some(redacted_prompt_manifest_preview(
        &section.replace(&sendfile_key, "[redacted]"),
    ));
    manifest_layers.push(layer);
}
