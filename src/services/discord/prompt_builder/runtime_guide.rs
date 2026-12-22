mod binding;
mod templates;

use std::cell::OnceCell;
use std::sync::LazyLock;

use poise::serenity_prelude::ChannelId;
use regex::{Captures, Regex};

use super::SharedPromptProfile;
use super::manifest::prompt_manifest_layer;
use crate::db::prompt_manifests::{PromptContentVisibility, PromptManifestLayer};
use crate::domain::bot_role::UtilityBotRole;
use crate::utils::discord::discord_token_hash;
use adk_runtime::credential::{is_valid_bot_name, resolved_config_bot_name};
pub(in crate::services::discord) use binding::Bindings;
pub(super) use templates::render_section_body;
use templates::{GUIDE_FILE, TOOL_OUTPUT_FILE, profile_template};
pub(in crate::services::discord) use templates::{Rendered, render_section};

static BINDING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{([^{}\r\n]*)\}\}").expect("valid prompt binding regex"));

pub(super) struct PromptViewModel<'a> {
    channel_id: ChannelId,
    agent_id: Option<&'a str>,
    token: &'a str,
    bindings: OnceCell<Bindings>,
}

impl<'a> PromptViewModel<'a> {
    pub(super) fn new(channel_id: ChannelId, agent_id: Option<&'a str>, token: &'a str) -> Self {
        Self {
            channel_id,
            agent_id,
            token,
            bindings: OnceCell::new(),
        }
    }

    fn bot_name(&self) -> String {
        crate::config::runtime_config_optional()
            .and_then(|config| {
                resolved_config_bot_name(&config, self.token)
                    .filter(|name| name != self.token && is_valid_bot_name(name))
                    .or_else(|| {
                        config
                            .discord
                            .provider_bot(false)
                            .map(|(name, _)| name.to_owned())
                    })
            })
            .unwrap_or_else(|| "provider".to_owned())
    }

    pub(super) fn bindings(&self) -> &Bindings {
        self.bindings.get_or_init(|| {
            let agent_id = self.agent_id.filter(|id| !id.trim().is_empty());
            Bindings::default()
                .value("channel_id", Some(self.channel_id.get().to_string()))
                .value("agent.id", agent_id.map(str::to_owned))
                .value("bot.name", Some(self.bot_name()))
                .value(
                    "bot.command",
                    Some(UtilityBotRole::Command.alias().to_owned()),
                )
                .value(
                    "bot.announce",
                    Some(UtilityBotRole::Command.alias().to_owned()),
                )
                .value(
                    "bot.notify",
                    Some(UtilityBotRole::Notify.alias().to_owned()),
                )
        })
    }

    pub(super) fn render(&self, template: &str) -> String {
        BINDING
            .replace_all(template, |captures: &Captures<'_>| {
                self.bindings()
                    .lookup(&captures[1], None)
                    .flatten()
                    .unwrap_or(&captures[0])
                    .to_owned()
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
        layers.push(self.manifest_layer(name, reason, &self.text));
    }

    pub(super) fn manifest_layer(
        &self,
        name: &str,
        reason: Option<String>,
        content: &str,
    ) -> PromptManifestLayer {
        let mut layer = prompt_manifest_layer(name, &self.source, reason, self.visibility, content);
        layer.is_truncated = self.truncated;
        if self.visibility == PromptContentVisibility::UserDerived {
            layer.redacted_preview = Some("[redacted]".to_owned());
        }
        layer
    }
}

pub(super) fn append(
    system_prompt: &mut String,
    manifest_layers: &mut Vec<PromptManifestLayer>,
    profile: SharedPromptProfile,
    view_model: &PromptViewModel<'_>,
) {
    if profile == SharedPromptProfile::Headless {
        return;
    }
    let Some(root) = crate::config::runtime_root() else {
        return;
    };
    let sendfile_key =
        (!view_model.token.trim().is_empty()).then(|| discord_token_hash(view_model.token));
    let profile = profile.as_str();
    let values = view_model
        .bindings()
        .clone()
        .value("sendfile_key", sendfile_key);
    let Some(mut guide) = profile_template(&root, GUIDE_FILE, profile, &values) else {
        return;
    };
    let logical =
        crate::services::discord::session_runtime::known_thread_parent(view_model.channel_id)
            .map(ChannelId::new)
            .unwrap_or(view_model.channel_id);
    if crate::services::channel_roles::config_projection::channel_a2ui_enabled(logical, None) {
        guide
            .text
            .push_str("\nInteractive Discord cards are enabled here. See `agentdesk guide cards`.");
    }
    guide.text.insert(0, '\n');
    guide.text.insert_str(
        0,
        crate::services::discord::response_sanitizer::RUNTIME_GUIDE_HEADER,
    );
    guide.append_to(
        system_prompt,
        manifest_layers,
        "agentdesk_runtime_guide",
        Some(format!("profile={profile}")),
    );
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
        let files = PromptSection::ALL.map(|section| super::templates::section_template(section).0);
        install(root, &files);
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
