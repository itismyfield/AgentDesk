use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use poise::serenity_prelude::ChannelId;
use regex::{Captures, Regex};

use super::SharedPromptProfile;
use super::manifest::{prompt_manifest_layer, redacted_prompt_manifest_preview};
use crate::db::prompt_manifests::{PromptContentVisibility, PromptManifestLayer};
use crate::services::discord::settings::read_profile_prompt;
use crate::utils::discord::discord_token_hash;

const GUIDE_FILE: &str = "agentdesk-runtime-guide.md";
const TOOL_OUTPUT_FILE: &str = "tool-output-efficiency.md";

static BINDING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{([A-Za-z0-9_.]+)\}\}").expect("valid prompt binding regex"));

fn template_path(root: &Path, file: &str) -> PathBuf {
    let override_path = crate::runtime_layout::config_dir(root).join(file);
    match override_path.symlink_metadata() {
        Err(error) if error.kind() == ErrorKind::NotFound => root.join("prompts").join(file),
        _ => override_path,
    }
}

pub(super) struct PromptViewModel<'a> {
    channel_id: String,
    agent_id: Option<&'a str>,
}

impl<'a> PromptViewModel<'a> {
    pub(super) fn new(channel_id: ChannelId, agent_id: Option<&'a str>) -> Self {
        Self {
            channel_id: channel_id.get().to_string(),
            agent_id,
        }
    }

    pub(super) fn render(&self, template: &str) -> String {
        self.render_with_key(template, None)
    }

    fn render_with_key(&self, template: &str, sendfile_key: Option<&str>) -> String {
        bind_template(template, |name| match name {
            "channel_id" => Some(self.channel_id.as_str()),
            "agent.id" => self.agent_id,
            "sendfile_key" => sendfile_key,
            _ => None,
        })
    }
}

/// Render registered session values in a single pass. Keep unknown names literal.
fn bind_template<'a>(template: &str, lookup: impl Fn(&str) -> Option<&'a str>) -> String {
    BINDING
        .replace_all(template, |captures: &Captures<'_>| {
            lookup(&captures[1]).map_or_else(|| captures[0].to_owned(), str::to_owned)
        })
        .into_owned()
}

pub(super) fn append(
    system_prompt: &mut String,
    manifest_layers: &mut Vec<PromptManifestLayer>,
    profile: SharedPromptProfile,
    view_model: &PromptViewModel<'_>,
    token: &str,
) {
    if profile == SharedPromptProfile::Headless {
        return;
    }
    let Some(root) = crate::config::runtime_root() else {
        return;
    };
    let path = template_path(&root, GUIDE_FILE);
    let sendfile_key = discord_token_hash(token);
    let profile = profile.as_str();
    let Some(body) = read_profile_prompt(&path, profile, 2_000, |section| {
        view_model.render_with_key(&section, Some(&sendfile_key))
    }) else {
        return;
    };

    let section = format!("[AgentDesk Runtime Guide]\n{}", body.text);
    system_prompt.push_str("\n\n");
    system_prompt.push_str(&section);
    let mut layer = prompt_manifest_layer(
        "agentdesk_runtime_guide",
        &path.strip_prefix(&root).unwrap_or(&path).to_string_lossy(),
        Some(format!("profile={profile}")),
        PromptContentVisibility::UserDerived,
        &section,
    );
    layer.is_truncated = body.truncated;
    // Keep the hash for the exact rendered text and mask the key before clipping the preview.
    layer.redacted_preview = Some(redacted_prompt_manifest_preview(
        &section.replace(&sendfile_key, "[redacted]"),
    ));
    manifest_layers.push(layer);
}

pub(super) fn append_tool_output_efficiency(
    system_prompt: &mut String,
    manifest_layers: &mut Vec<PromptManifestLayer>,
) {
    let Some(root) = crate::config::runtime_root() else {
        return;
    };
    let path = template_path(&root, TOOL_OUTPUT_FILE);
    let Some(body) = read_profile_prompt(&path, "all", 2_000, std::convert::identity) else {
        return;
    };
    if BINDING.is_match(&body.text) {
        tracing::warn!(path = %path.display(), "unknown binding in tool_output_efficiency template; omitting section");
        return;
    }

    let visibility = if path.starts_with(crate::runtime_layout::config_dir(&root)) {
        PromptContentVisibility::UserDerived
    } else {
        PromptContentVisibility::AdkProvided
    };
    system_prompt.push_str("\n\n");
    system_prompt.push_str(&body.text);
    let mut layer = prompt_manifest_layer(
        "tool_output_efficiency",
        "prompt_builder.tool_output_efficiency_guidance",
        None,
        visibility,
        &body.text,
    );
    layer.is_truncated = body.truncated;
    manifest_layers.push(layer);
}
