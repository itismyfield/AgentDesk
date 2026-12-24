use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use pulldown_cmark::{Event, HeadingLevel, Parser, Tag};

use super::binding::{self, Bindings};
use crate::db::prompt_manifests::PromptContentVisibility;
use crate::services::discord::response_sanitizer::{PromptSection, RUNTIME_GUIDE_HEADER};
use crate::services::discord::settings::{matching_profile_sections, render_profile_prompt_text};

pub(super) const GUIDE_FILE: &str = "agentdesk-runtime-guide.md";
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
    pub(in crate::services::discord::prompt_builder) truncated: bool,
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
    let header = if file == GUIDE_FILE {
        RUNTIME_GUIDE_HEADER.len() + 1
    } else {
        0
    };
    let body = render_profile_prompt_text(&raw, &path, profile, 2_000 - header, |sections| {
        let render = |section: &str| {
            binding::render(file, section, values, &mut |name| {
                if file == TOOL_OUTPUT_FILE || name != TOOL_OUTPUT_FILE {
                    return None;
                }
                Some(profile_template(root, TOOL_OUTPUT_FILE, "all", &Bindings::default())?.text)
            })
        };
        let mut rendered = Vec::new();
        for section in sections {
            match render(&section) {
                Some(body) if file == GUIDE_FILE => rendered.extend(
                    markdown_sections(&body)
                        .into_iter()
                        .filter(|(_, body)| !body.is_empty())
                        .map(|(_, body)| body.to_owned()),
                ),
                Some(body) => rendered.push(body),
                None if file == GUIDE_FILE => {
                    let siblings: Vec<_> = markdown_sections(&section)
                        .into_iter()
                        .map(|(_, body)| body)
                        .filter(|body| !body.trim().is_empty())
                        .collect();
                    if siblings.len() > 1
                        && siblings.iter().all(|body| binding::complete_fragment(body))
                    {
                        rendered.extend(siblings.into_iter().filter_map(render));
                    }
                }
                None => return None,
            }
        }
        Some(rendered)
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
    let mut rendered = render_section_body(section, values)?;
    rendered.text = section.frame(&rendered.text);
    Some(rendered)
}

pub(in crate::services::discord::prompt_builder) const SECRETARY_POLICY: &str = r#"[Secretary Policy]
말투·업무 범위는 역할이, 결제·발송·비밀값 처리는 내장 안전 규칙이 우선한다. 해석·근거를 밝히고 넓게 살펴 이번 턴 확인값만 짧게 보고한다. 도구 제공은 로그인·조회 성공이 아니다. 상태 변경·결제·발송 전 확인받고 결과가 불확실하면 먼저 조회한다. 중단을 존중하고 비밀값을 숨긴다. 후속 예약은 도구로 등록한 뒤에만 약속한다."#;
pub(in crate::services::discord::prompt_builder) const SECRETARY_ACK: &str =
    "먼저 짧게 접수를 알린 뒤 작업한다.";

pub(in crate::services::discord::prompt_builder) fn render_secretary_policy(
    human: bool,
) -> Rendered {
    let mut body = SECRETARY_POLICY.to_owned();
    if human {
        body.push('\n');
        body.push_str(SECRETARY_ACK);
    }
    Rendered {
        text: PromptSection::SecretaryPolicy.frame(&body),
        source: "builtin:secretary_policy".to_owned(),
        visibility: PromptContentVisibility::AdkProvided,
        truncated: false,
    }
}

pub(super) fn section_template(
    section: PromptSection,
) -> Option<(&'static str, Option<&'static str>)> {
    Some(match section {
        PromptSection::Base => ("base-discord.md", None),
        PromptSection::Compression => ("context-compression.md", None),
        PromptSection::Rules => ("shared-agent-rules-index.md", None),
        PromptSection::Api => ("adk-api-usage.md", None),
        PromptSection::Memory => ("proactive-memory-guidance.md", None),
        PromptSection::Peers => ("peer-agent-directory.md", None),
        PromptSection::ReviewRules => ("review-rules.md", Some("prompt_builder.review_rules")),
        PromptSection::ReviewTuning => (
            "review-tuning.md",
            Some("settings.load_review_tuning_guidance"),
        ),
        PromptSection::LiteChannelRules => (
            "lite-channel-rules.md",
            Some("prompt_builder.lite_channel_rules"),
        ),
        PromptSection::SharedAgentRules => (
            "shared-agent-rules.md",
            Some("settings.load_shared_prompt_for_profile"),
        ),
        PromptSection::RoleBinding => (
            "channel-role-binding.md",
            Some("prompt_builder.role_binding_contract"),
        ),
        PromptSection::LongtermMemory => (
            "longterm-memory.md",
            Some("prompt_builder.longterm_memory_contract"),
        ),
        PromptSection::SecretaryPolicy => return None,
        PromptSection::SecretaryDelegation => (
            "secretary-delegation.md",
            Some("settings.render_secretary_delegation"),
        ),
        PromptSection::ToolOutputEfficiency => (TOOL_OUTPUT_FILE, None),
        PromptSection::RuntimeGuide => (GUIDE_FILE, None),
    })
}

pub(in crate::services::discord::prompt_builder) fn render_section_body(
    section: PromptSection,
    values: &Bindings,
) -> Option<Rendered> {
    let (file, default_source) = section_template(section)?;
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
        text: body,
        source: match (visibility, default_source) {
            (PromptContentVisibility::AdkProvided, Some(source)) => source.to_owned(),
            _ => source,
        },
        visibility,
        truncated: false,
    })
}
