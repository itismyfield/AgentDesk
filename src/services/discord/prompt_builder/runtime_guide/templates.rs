use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::binding::{self, Bindings};
use crate::db::prompt_manifests::PromptContentVisibility;
use crate::services::discord::response_sanitizer::PromptSection;
use crate::services::discord::settings::read_profile_prompt;

pub(super) const GUIDE_FILE: &str = "agentdesk-runtime-guide.md";
pub(super) const TOOL_OUTPUT_FILE: &str = "tool-output-efficiency.md";

fn template_path(root: &Path, file: &str) -> PathBuf {
    let override_path = crate::runtime_layout::config_dir(root).join(file);
    match override_path.symlink_metadata() {
        Err(error) if error.kind() == ErrorKind::NotFound => root.join("prompts").join(file),
        _ => override_path,
    }
}

pub(in crate::services::discord) struct Rendered {
    pub text: String,
    pub source: String,
    pub visibility: PromptContentVisibility,
    pub(super) truncated: bool,
}

pub(super) fn profile_template(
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
