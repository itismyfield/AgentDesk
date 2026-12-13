mod binding;

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use poise::serenity_prelude::ChannelId;
use regex::{Captures, Regex};

use super::SharedPromptProfile;
use super::manifest::{prompt_manifest_layer, redacted_prompt_manifest_preview};
use crate::db::prompt_manifests::{PromptContentVisibility, PromptManifestLayer};
use crate::services::discord::response_sanitizer::PromptSection;
use crate::services::discord::settings::read_profile_prompt;
use crate::utils::discord::discord_token_hash;
pub(in crate::services::discord) use binding::Bindings;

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
        BINDING
            .replace_all(template, |captures: &Captures<'_>| {
                match &captures[1] {
                    "channel_id" => Some(self.channel_id.as_str()),
                    "agent.id" => self.agent_id,
                    _ => None,
                }
                .map_or_else(|| captures[0].to_owned(), str::to_owned)
            })
            .into_owned()
    }
}

pub(in crate::services::discord) struct Rendered {
    pub text: String,
    pub source: String,
    pub visibility: PromptContentVisibility,
    truncated: bool,
}

impl Rendered {
    pub(super) fn append_to(
        self,
        prompt: &mut String,
        layers: &mut Vec<PromptManifestLayer>,
        name: &str,
        reason: Option<String>,
    ) {
        if !prompt.is_empty() {
            prompt.push_str("\n\n");
        }
        prompt.push_str(&self.text);
        let mut layer =
            prompt_manifest_layer(name, &self.source, reason, self.visibility, &self.text);
        layer.is_truncated = self.truncated;
        layers.push(layer);
    }
}

fn profile_template(
    root: &Path,
    file: &'static str,
    profile: &str,
    values: &Bindings,
) -> Option<Rendered> {
    let path = template_path(root, file);
    let visibility =
        if file == GUIDE_FILE || path.starts_with(crate::runtime_layout::config_dir(root)) {
            PromptContentVisibility::UserDerived
        } else {
            PromptContentVisibility::AdkProvided
        };
    let body = read_profile_prompt(&path, profile, 2_000, |section| {
        binding::render(file, &section, values, &mut |name| {
            if file == TOOL_OUTPUT_FILE || name != TOOL_OUTPUT_FILE {
                return None;
            }
            Some(profile_template(root, TOOL_OUTPUT_FILE, "all", &Bindings::default())?.text)
        })
    })?;
    Some(Rendered {
        text: body.text,
        source: path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned(),
        visibility,
        truncated: body.truncated,
    })
}

pub(in crate::services::discord) fn render_section(
    section: PromptSection,
    values: &Bindings,
) -> Option<Rendered> {
    let file = match section {
        PromptSection::Base => "base-discord.md",
        PromptSection::Compression => "context-compression.md",
        PromptSection::Rules => "shared-agent-rules-index.md",
        PromptSection::Api => "adk-api-usage.md",
        PromptSection::Memory => "proactive-memory-guidance.md",
        PromptSection::Peers => "peer-agent-directory.md",
    };
    let root = crate::config::runtime_root()?;
    let path = template_path(&root, file);
    let source = path
        .strip_prefix(&root)
        .unwrap_or(&path)
        .to_string_lossy()
        .into_owned();
    let mut visibility = if path.starts_with(crate::runtime_layout::config_dir(&root)) {
        PromptContentVisibility::UserDerived
    } else {
        PromptContentVisibility::AdkProvided
    };
    #[cfg(test)]
    let path = if path.starts_with(root.join("prompts")) && !root.join("prompts").exists() {
        Path::new(crate::runtime_layout::REPO_ROOT)
            .join("prompts")
            .join(file)
    } else {
        path
    };
    let raw = std::fs::read_to_string(path)
        .map_err(|_| {
            tracing::warn!(
                template = file,
                offset = 0,
                binding = "source",
                "unreadable registered template; omitting section"
            );
        })
        .ok()?;
    let body = binding::render(
        file,
        raw.trim_end_matches(['\r', '\n']),
        values,
        &mut |name| {
            if name != TOOL_OUTPUT_FILE {
                return None;
            }
            let part = profile_template(&root, TOOL_OUTPUT_FILE, "all", &Bindings::default())?;
            if part.visibility == PromptContentVisibility::UserDerived {
                visibility = part.visibility;
            }
            Some(part.text)
        },
    )?;
    if body.trim().is_empty() {
        return None;
    }
    Some(Rendered {
        text: section.frame(&body),
        source,
        visibility,
        truncated: false,
    })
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
    let sendfile_key = discord_token_hash(token);
    let profile = profile.as_str();
    let values = Bindings::default()
        .value("channel_id", Some(view_model.channel_id.clone()))
        .value(
            "agent.id",
            view_model
                .agent_id
                .filter(|v| !v.trim().is_empty())
                .map(str::to_owned),
        )
        .value("sendfile_key", Some(sendfile_key.clone()));
    let Some(mut guide) = profile_template(&root, GUIDE_FILE, profile, &values) else {
        return;
    };
    guide.text.insert_str(0, "[AgentDesk Runtime Guide]\n");
    let preview =
        redacted_prompt_manifest_preview(&guide.text.replace(&sendfile_key, "[redacted]"));
    guide.append_to(
        system_prompt,
        manifest_layers,
        "agentdesk_runtime_guide",
        Some(format!("profile={profile}")),
    );
    if let Some(layer) = manifest_layers.last_mut() {
        layer.redacted_preview = Some(preview);
    }
}

pub(super) fn append_tool_output_efficiency(
    system_prompt: &mut String,
    manifest_layers: &mut Vec<PromptManifestLayer>,
) {
    if let Some(root) = crate::config::runtime_root()
        && let Some(body) = profile_template(&root, TOOL_OUTPUT_FILE, "all", &Bindings::default())
    {
        body.append_to(
            system_prompt,
            manifest_layers,
            "tool_output_efficiency",
            None,
        );
    }
}
