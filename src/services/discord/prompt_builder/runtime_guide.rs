use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use poise::serenity_prelude::ChannelId;
use pulldown_cmark::{Event, HeadingLevel, Parser, Tag};
use regex::{Captures, Regex};

use super::SharedPromptProfile;
use super::manifest::{prompt_manifest_layer, redacted_prompt_manifest_preview};
use crate::db::prompt_manifests::{PromptContentVisibility, PromptManifestLayer};
use crate::domain::bot_role::UtilityBotRole;
use crate::services::discord::settings::{matching_profile_sections, render_profile_prompt_text};
use crate::utils::discord::discord_token_hash;
use adk_runtime::credential::{is_valid_bot_name, resolved_config_bot_name};

const GUIDE_FILE: &str = "agentdesk-runtime-guide.md";
const GUIDE_HEADER: &str = "[AgentDesk Runtime Guide]\n";
const TOOL_OUTPUT_FILE: &str = "tool-output-efficiency.md";

static BINDING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{([^{}\r\n]*)\}\}").expect("valid prompt binding regex"));

fn markdown_sections(text: &str) -> Vec<(&str, &str)> {
    let mut starts = vec![("", 0)];
    let mut depth = 0;
    for (event, range) in Parser::new(text).into_offset_iter() {
        match event {
            Event::Start(tag) => {
                if depth == 0
                    && matches!(tag, Tag::Heading(HeadingLevel::H2, ..))
                    && let Some(name) = text[range.clone()]
                        .lines()
                        .next()
                        .and_then(|line| line.trim_start().strip_prefix("## "))
                    && !name.trim().is_empty()
                {
                    starts.push((name.trim(), range.start));
                }
                depth += 1;
            }
            Event::End(_) => depth -= 1,
            _ => {}
        }
    }
    starts
        .iter()
        .enumerate()
        .map(|(i, &(name, start))| {
            (
                name,
                &text[start..starts.get(i + 1).map_or(text.len(), |s| s.1)],
            )
        })
        .collect()
}

fn read_template(root: &Path, file: &str, profile: &str) -> Option<(PathBuf, String)> {
    let base = root.join("prompts").join(file);
    let local = crate::runtime_layout::config_dir(root).join(file);
    if local
        .symlink_metadata()
        .is_err_and(|e| e.kind() == ErrorKind::NotFound)
    {
        let text = fs::read_to_string(&base).ok()?;
        return Some((base, text));
    }
    let text = fs::read_to_string(&local).ok()?;
    if markdown_sections(&text).len() == 1 {
        return Some((local, text));
    }
    let default = match fs::read_to_string(&base) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => return Some((local, text)),
        Err(e) => {
            tracing::warn!(path = %base.display(), error = %e, "could not merge default prompt");
            return None;
        }
    };
    let visible = |s: &str| matching_profile_sections(s, profile).concat();
    let replacement = visible(&text);
    let overrides = markdown_sections(&replacement);
    if overrides.len() == 1 {
        return Some((base, default));
    }
    let default = visible(&default);
    let mut sections = markdown_sections(&default);
    let mut slots: BTreeMap<_, _> = sections
        .iter()
        .enumerate()
        .map(|(index, &(name, _))| (name, index))
        .collect();
    for (name, body) in overrides.into_iter().skip(1) {
        if let Some(&index) = slots.get(name) {
            sections[index].1 = body;
        } else {
            slots.insert(name, sections.len());
            sections.push((name, body));
        }
    }
    let mut merged = String::new();
    for (_, body) in sections {
        if !merged.is_empty() && !merged.ends_with('\n') {
            merged.push('\n');
        }
        merged.push_str(body);
    }
    Some((local, merged))
}

pub(super) struct PromptViewModel<'a> {
    channel_id: String,
    agent_id: Option<&'a str>,
    token: &'a str,
    bot_name: OnceCell<String>,
}

impl<'a> PromptViewModel<'a> {
    pub(super) fn new(channel_id: ChannelId, agent_id: Option<&'a str>, token: &'a str) -> Self {
        Self {
            channel_id: channel_id.get().to_string(),
            agent_id,
            token,
            bot_name: OnceCell::new(),
        }
    }

    fn bot_name(&self) -> &str {
        self.bot_name.get_or_init(|| {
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
        })
    }

    fn bind(&self, template: &str, key: Option<&str>) -> (String, bool) {
        let mut complete = true;
        let text = BINDING.replace_all(template, |c: &Captures<'_>| {
            match &c[1] {
                "channel_id" => Some(self.channel_id.as_str()),
                "agent.id" => self.agent_id,
                "sendfile_key" => key,
                "bot.name" => Some(self.bot_name()),
                "bot.announce" => Some(UtilityBotRole::Announce.alias()),
                "bot.notify" => Some(UtilityBotRole::Notify.alias()),
                _ => None,
            }
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| {
                complete = false;
                &c[0]
            })
            .to_owned()
        });
        (text.into_owned(), complete)
    }

    pub(super) fn render(&self, template: &str) -> String {
        self.bind(template, None).0
    }

    pub(super) fn render_checked(
        &self,
        template: &str,
        key: Option<&str>,
    ) -> Result<String, &'static str> {
        let (text, complete) = self.bind(template, key);
        complete
            .then_some(text)
            .ok_or("unknown or unavailable runtime guide binding")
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
    let profile = profile.as_str();
    let Some((path, raw)) = read_template(&root, GUIDE_FILE, profile) else {
        return;
    };
    let sendfile_key =
        (!view_model.token.trim().is_empty()).then(|| discord_token_hash(view_model.token));
    let Some(body) = render_profile_prompt_text(
        &raw,
        &path,
        profile,
        2_000 - GUIDE_HEADER.len(),
        |sections| {
            sections
                .iter()
                .flat_map(|s| markdown_sections(s).into_iter().map(|(_, body)| body))
                .filter(|body| !body.is_empty())
                .map(|body| view_model.render_checked(body, sendfile_key.as_deref()))
                .collect::<Result<Vec<_>, _>>()
                .inspect_err(|reason| {
                    tracing::warn!(path = %path.display(), %reason, "omitting runtime guide");
                })
                .ok()
        },
    ) else {
        return;
    };

    let section = format!("{GUIDE_HEADER}{}", body.text);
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
    if let Some(key) = sendfile_key {
        layer.redacted_preview = Some(redacted_prompt_manifest_preview(
            &section.replace(&key, "[redacted]"),
        ));
    }
    manifest_layers.push(layer);
}

pub(super) fn append_tool_output_efficiency(
    system_prompt: &mut String,
    manifest_layers: &mut Vec<PromptManifestLayer>,
) {
    let Some(root) = crate::config::runtime_root() else {
        return;
    };
    let Some((path, raw)) = read_template(&root, TOOL_OUTPUT_FILE, "all") else {
        return;
    };
    let Some(body) = render_profile_prompt_text(&raw, &path, "all", 2_000, Some) else {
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
