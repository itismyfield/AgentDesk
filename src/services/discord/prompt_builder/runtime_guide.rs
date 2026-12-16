mod binding;
mod templates;

use std::sync::LazyLock;

use poise::serenity_prelude::ChannelId;
use regex::{Captures, Regex};

use super::SharedPromptProfile;
use super::manifest::{prompt_manifest_layer, redacted_prompt_manifest_preview};
use crate::db::prompt_manifests::PromptManifestLayer;
use crate::utils::discord::discord_token_hash;
pub(in crate::services::discord) use binding::Bindings;
use templates::{GUIDE_FILE, TOOL_OUTPUT_FILE, profile_template};
pub(in crate::services::discord) use templates::{Rendered, render_section};

static BINDING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{([A-Za-z0-9_.]+)\}\}").expect("valid prompt binding regex"));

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

#[cfg(test)]
pub(in crate::services::discord) mod template_fixtures {
    use super::{Bindings, TOOL_OUTPUT_FILE, render_section};
    use crate::config::TestRuntimeRootGuard;
    use crate::db::prompt_manifests::PromptContentVisibility;
    use crate::services::discord::response_sanitizer::PromptSection;
    use std::fs;
    use std::path::Path;

    fn install(root: &Path, files: &[&str]) {
        let source = Path::new(crate::runtime_layout::REPO_ROOT).join("prompts");
        let target = root.join("prompts");
        fs::create_dir_all(&target).unwrap();
        for &file in files {
            fs::copy(source.join(file), target.join(file)).unwrap();
        }
    }

    pub(in crate::services::discord) fn install_prompt_templates(root: &Path) {
        install(
            root,
            &[
                "base-discord.md",
                "context-compression.md",
                "shared-agent-rules-index.md",
                "adk-api-usage.md",
                "proactive-memory-guidance.md",
                "peer-agent-directory.md",
            ],
        );
    }

    pub(in crate::services::discord) fn runtime_with_prompt_templates() -> TestRuntimeRootGuard {
        let root = TestRuntimeRootGuard::new();
        install_prompt_templates(root.path());
        root
    }

    pub(in crate::services::discord) fn runtime_with_tool_output_template() -> TestRuntimeRootGuard
    {
        let root = TestRuntimeRootGuard::with_isolated_config();
        install_prompt_templates(root.path());
        install(root.path(), &[TOOL_OUTPUT_FILE]);
        root
    }

    #[test]
    fn registered_template_reads_only_the_installed_root() {
        let root = TestRuntimeRootGuard::with_isolated_config();
        let render = || render_section(PromptSection::Compression, &Bindings::default());
        assert!(
            render().is_none(),
            "an empty runtime root has no registered template"
        );

        install_prompt_templates(root.path());
        let registered = render().expect("registered template installed in the runtime root");
        assert_eq!(
            Path::new(&registered.source),
            Path::new("prompts/context-compression.md")
        );
        assert_eq!(registered.visibility, PromptContentVisibility::AdkProvided);
        assert!(registered.text.contains("[Context Compression]"));
    }
}
