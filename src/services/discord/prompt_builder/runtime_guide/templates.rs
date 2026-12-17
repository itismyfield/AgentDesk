use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use pulldown_cmark::{Event, HeadingLevel, Parser, Tag};

use super::binding::{self, Bindings};
use crate::db::prompt_manifests::PromptContentVisibility;
use crate::services::discord::response_sanitizer::PromptSection;
use crate::services::discord::settings::{matching_profile_sections, render_profile_prompt_text};

pub(super) const GUIDE_FILE: &str = "agentdesk-runtime-guide.md";
pub(super) const GUIDE_HEADER: &str = "[AgentDesk Runtime Guide]\n";
pub(super) const TOOL_OUTPUT_FILE: &str = "tool-output-efficiency.md";

fn template_path(root: &Path, file: &str) -> PathBuf {
    let override_path = crate::runtime_layout::config_dir(root).join(file);
    match override_path.symlink_metadata() {
        Err(error) if error.kind() == ErrorKind::NotFound => root.join("prompts").join(file),
        _ => override_path,
    }
}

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
    let local = template_path(root, file);
    let text = fs::read_to_string(&local).ok()?;
    if local == base || markdown_sections(&text).len() == 1 {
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
    let (path, raw) = read_template(root, file, profile)?;
    let visibility =
        if file == GUIDE_FILE || path.starts_with(crate::runtime_layout::config_dir(root)) {
            PromptContentVisibility::UserDerived
        } else {
            PromptContentVisibility::AdkProvided
        };
    let header = if file == GUIDE_FILE { GUIDE_HEADER } else { "" };
    let body =
        render_profile_prompt_text(&raw, &path, profile, 2_000 - header.len(), |sections| {
            let rendered = sections
                .iter()
                .map(|section| {
                    binding::render(file, section, values, &mut |name| {
                        if file == TOOL_OUTPUT_FILE || name != TOOL_OUTPUT_FILE {
                            return None;
                        }
                        Some(
                            profile_template(root, TOOL_OUTPUT_FILE, "all", &Bindings::default())?
                                .text,
                        )
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            if file != GUIDE_FILE {
                return Some(rendered);
            }
            Some(
                rendered
                    .iter()
                    .flat_map(|section| markdown_sections(section))
                    .filter(|(_, body)| !body.is_empty())
                    .map(|(_, body)| body.to_owned())
                    .collect(),
            )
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
    let raw = fs::read_to_string(path)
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
