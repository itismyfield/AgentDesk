use std::ops::Range;

use chrono::{DateTime, Utc};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::db::{
    prompt_manifests::{PromptContentVisibility, PromptManifest, PromptManifestLayer},
    provider_session_prompts::SessionPrompt,
};
use crate::domain::memory::{ANCHOR_CONTEXT_END, ANCHOR_CONTEXT_POLICY, ANCHOR_CONTEXT_START};
use crate::services::discord::prompt_builder::{audit::CanonPrompt, system_prompt_audit::redact};
use crate::services::discord::response_sanitizer::{PromptSection, RUNTIME_GUIDE_HEADER};
use crate::services::provider::ProviderKind;

#[cfg_attr(test, derive(ts_rs::TS), ts(rename = "PromptAuditOrigin"))]
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Origin {
    CurrentSession,
    LatestSaved,
    Unavailable,
}

#[cfg_attr(test, derive(ts_rs::TS), ts(rename = "PromptAuditSource"))]
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    CanonFile,
    Memento,
    Runtime,
    Conditional,
}

#[cfg_attr(test, derive(ts_rs::TS), ts(rename = "PromptAuditSection"))]
#[derive(Serialize)]
pub(super) struct Section {
    name: String,
    source: Source,
    path: Option<&'static str>,
    chars: usize,
    text: String,
    masked_count: usize,
}

struct Segment<'a> {
    range: Range<usize>,
    name: &'a str,
    source: Source,
    path: Option<&'static str>,
}

#[cfg_attr(test, derive(ts_rs::TS), ts(rename = "PromptAuditResponse"))]
#[derive(Serialize)]
pub(crate) struct PromptResponse {
    agent_id: String,
    provider: String,
    session_id: Option<String>,
    origin: Origin,
    session_started_at: Option<DateTime<Utc>>,
    masked_count: usize,
    sections: Vec<Section>,
}

pub(super) fn prompt_response(
    id: &str,
    provider: &ProviderKind,
    current: Option<String>,
    snapshot: Option<&SessionPrompt>,
    manifest: Option<&PromptManifest>,
    canon: &[CanonPrompt],
) -> PromptResponse {
    let (origin, sections) = match snapshot {
        Some(saved) => (
            if current.is_some() {
                Origin::CurrentSession
            } else {
                Origin::LatestSaved
            },
            saved_sections(&saved.system_prompt, manifest, canon),
        ),
        // Lookup and redaction reuse /system-prompt's saved-copy path, but a missing copy is not
        // rebuilt here: Discord's rebuild depends on the requesting user.
        None => (Origin::Unavailable, Vec::new()),
    };
    let session_id = snapshot
        .map(|saved| saved.provider_session_id.as_str())
        .or(current.as_deref());
    PromptResponse {
        agent_id: redact(id).0,
        provider: provider.as_str().to_owned(),
        session_id: session_id.map(|session| redact(session).0),
        origin,
        session_started_at: snapshot.map(|saved| saved.started_at),
        masked_count: sections.iter().map(|section| section.masked_count).sum(),
        sections,
    }
}

fn classify(name: &str, source: Option<&str>) -> Option<(Source, Option<&'static str>)> {
    Some(match name {
        "role_prompt" => (Source::CanonFile, Some("agents/role.prompt.md")),
        "shared_agent_rules" if source == Some("settings.load_shared_prompt_for_profile") => {
            (Source::CanonFile, Some("agents/_shared.prompt.md"))
        }
        "agentdesk_runtime_guide" => (Source::Runtime, Some("prompts/agentdesk-runtime-guide.md")),
        "shared_agent_rules"
        | "shared_knowledge"
        | "tool_output_efficiency"
        | "role_binding_contract" => (Source::Runtime, None),
        "context_compression"
        | "memory_guidance"
        | "api_friction_guidance"
        | "longterm_catalog"
        | "longterm_memory_contract"
        | "review_rules"
        | "review_tuning"
        | "lite_channel_rules"
        | "queued_turn_rules"
        | "dispatch_contract" => (Source::Conditional, None),
        _ => return None,
    })
}

fn locate(input: &str, content: &str) -> Option<Range<usize>> {
    let content = content.trim();
    if content.is_empty() {
        return None;
    }
    let mut matches = input.match_indices(content);
    let (start, _) = matches.next()?;
    matches
        .next()
        .is_none()
        .then_some(start..start + content.len())
}

fn locate_runtime_guide(input: &str, layer: &PromptManifestLayer) -> Option<Range<usize>> {
    let header = format!(
        "{}\n{RUNTIME_GUIDE_HEADER}\n",
        PromptSection::RuntimeGuide.boundary().0
    );
    let header = header.as_str();
    let chars = usize::try_from(layer.chars).ok()?;
    let mut matches = input.match_indices(header);
    let (start, _) = matches.next()?;
    if chars < header.len()
        || matches.next().is_some()
        || (start != 0 && !input[..start].ends_with('\n'))
    {
        return None;
    }
    let tail = &input[start..];
    let mut indices = tail.char_indices();
    indices.nth(chars - 1)?;
    let len = indices.next().map_or(tail.len(), |(offset, _)| offset);
    let end = start + len;
    if end < input.len() && !tail[..len].ends_with('\n') && !input[end..].starts_with('\n') {
        return None;
    }
    (hex::encode(Sha256::digest(&tail.as_bytes()[..len])) == layer.content_sha256)
        .then_some(start..end)
}

pub(super) fn anchor_context(input: &str) -> Option<Range<usize>> {
    let end = input.rfind(ANCHOR_CONTEXT_END)? + ANCHOR_CONTEXT_END.len();
    let (_, start) = input[..end]
        .match_indices(ANCHOR_CONTEXT_START)
        .filter_map(|(start, marker)| {
            let body = &input[start + marker.len()..end];
            let policy = if body.starts_with("[ANCHOR MEMORY]\n") {
                ""
            } else {
                body.split_once("\n[ANCHOR MEMORY]\n")?.0.trim_end()
            };
            (!policy.contains('\n')).then_some((policy == ANCHOR_CONTEXT_POLICY, start))
        })
        .max()?;
    Some(start..end)
}

fn saved_sections(
    input: &str,
    manifest: Option<&PromptManifest>,
    canon: &[CanonPrompt],
) -> Vec<Section> {
    let mut segments = Vec::new();
    if let Some(range) = anchor_context(input) {
        segments.push(Segment {
            range,
            name: "memento_anchors",
            source: Source::Memento,
            path: None,
        });
    }
    if let Some(manifest) = manifest {
        for layer in &manifest.layers {
            if !layer.enabled {
                continue;
            }
            let name = layer.layer_name.as_str();
            let Some((source, path)) = classify(name, layer.source.as_deref()) else {
                continue;
            };
            let range = match layer.full_content.as_deref() {
                Some(text) if !layer.is_truncated => locate(input, text),
                None if name == "agentdesk_runtime_guide"
                    && layer.content_visibility == PromptContentVisibility::UserDerived =>
                {
                    locate_runtime_guide(input, layer)
                }
                _ => None,
            };
            if let Some(range) = range {
                segments.push(Segment {
                    range,
                    name,
                    source,
                    path,
                });
            }
        }
    }
    for file in canon {
        if !segments.iter().any(|segment| segment.name == file.name)
            && let Some(range) = locate(input, &file.content)
        {
            segments.push(Segment {
                range,
                name: file.name,
                source: Source::CanonFile,
                path: Some(file.path),
            });
        }
    }
    segments.sort_by_key(|segment| (segment.range.start, std::cmp::Reverse(segment.range.end)));
    let mut cursor = 0;
    let mut sections = Vec::new();
    for segment in segments {
        if segment.range.start < cursor {
            continue;
        }
        push_section(input, runtime(cursor..segment.range.start), &mut sections);
        cursor = segment.range.end;
        push_section(input, segment, &mut sections);
    }
    push_section(input, runtime(cursor..input.len()), &mut sections);
    sections
}

fn runtime(range: Range<usize>) -> Segment<'static> {
    Segment {
        range,
        name: "runtime",
        source: Source::Runtime,
        path: None,
    }
}

fn push_section(input: &str, segment: Segment<'_>, sections: &mut Vec<Section>) {
    let raw = &input[segment.range];
    if raw.trim().is_empty() {
        return;
    }
    let (text, masked_count) = redact(raw);
    sections.push(Section {
        name: segment.name.to_owned(),
        source: segment.source,
        path: segment.path,
        chars: text.chars().count(),
        text,
        masked_count,
    });
}
