use std::fs;
use std::path::Path;

pub(super) const TRUNCATION_MARKER: &str = "\n[... truncated]";

#[derive(Clone, Debug)]
pub(in crate::services::discord) struct LoadedPrompt {
    pub text: String,
    pub truncated: bool,
}

pub(super) fn read_profile_prompt(
    path: &Path,
    profile: &str,
    max_chars: usize,
    render_section: impl Fn(String) -> String,
) -> Option<LoadedPrompt> {
    let raw = fs::read_to_string(path).ok()?;
    render_profile_prompt_text(&raw, path, profile, max_chars, |sections| {
        Some(sections.into_iter().map(render_section).collect())
    })
}

pub(in crate::services::discord) fn render_profile_prompt_text(
    raw: &str,
    path: &Path,
    profile: &str,
    max_chars: usize,
    render_sections: impl FnOnce(Vec<String>) -> Option<Vec<String>>,
) -> Option<LoadedPrompt> {
    let sections = render_sections(matching_profile_sections(raw, profile))?;
    let (mut text, truncated) = join_complete_sections_with_limit(&sections, max_chars);
    if truncated {
        if text.chars().count() + TRUNCATION_MARKER.len() > max_chars {
            (text, _) = join_complete_sections_with_limit(
                &sections,
                max_chars.saturating_sub(TRUNCATION_MARKER.len()),
            );
        }
        tracing::warn!(
            target: "agentdesk.shared_prompt",
            path = %path.display(),
            profile,
            max_chars,
            kept_chars = text.chars().count(),
            "profile prompt exceeded character budget; truncated at a complete section boundary"
        );
        text.push_str(TRUNCATION_MARKER);
    }
    (!text.trim().is_empty()).then_some(LoadedPrompt { text, truncated })
}

#[derive(Debug)]
enum ProfileSectionNode {
    Text(String),
    Profile {
        name: String,
        open_marker: String,
        close_marker: Option<String>,
        children: Vec<ProfileSectionNode>,
    },
}

fn profile_open_marker(line: &str) -> Option<String> {
    line.trim()
        .strip_prefix("<!-- profile:")
        .and_then(|rest| rest.strip_suffix("-->"))
        .map(|profile| profile.trim().to_ascii_lowercase())
}

fn parse_profile_nodes(
    lines: &[&str],
    cursor: &mut usize,
    nested: bool,
) -> (Vec<ProfileSectionNode>, bool) {
    let mut nodes = Vec::new();
    while *cursor < lines.len() {
        let line = lines[*cursor];
        if let Some(name) = profile_open_marker(line) {
            let open_marker = format!("{line}\n");
            *cursor += 1;
            let (children, closed) = parse_profile_nodes(lines, cursor, true);
            nodes.push(ProfileSectionNode::Profile {
                name,
                open_marker,
                close_marker: closed.then(|| "<!-- /profile -->\n".to_string()),
                children,
            });
            continue;
        }
        if line.trim() == "<!-- /profile -->" {
            *cursor += 1;
            if nested {
                return (nodes, true);
            }
            continue;
        }

        let mut text = String::new();
        while *cursor < lines.len()
            && profile_open_marker(lines[*cursor]).is_none()
            && lines[*cursor].trim() != "<!-- /profile -->"
        {
            text.push_str(lines[*cursor]);
            text.push('\n');
            *cursor += 1;
        }
        if !text.is_empty() {
            nodes.push(ProfileSectionNode::Text(text));
        }
    }
    (nodes, false)
}

fn render_profile_nodes(
    nodes: &[ProfileSectionNode],
    target: &str,
    parent_matches: bool,
    force_keep: bool,
) -> String {
    let mut rendered = String::new();
    for node in nodes {
        match node {
            ProfileSectionNode::Text(text) => {
                if parent_matches || force_keep {
                    rendered.push_str(text);
                }
            }
            ProfileSectionNode::Profile {
                name,
                open_marker,
                close_marker,
                children,
            } => {
                if force_keep || close_marker.is_none() {
                    rendered.push_str(open_marker);
                    rendered.push_str(&render_profile_nodes(children, target, true, true));
                    if let Some(close_marker) = close_marker {
                        rendered.push_str(close_marker);
                    }
                } else {
                    let section_matches = parent_matches && (name == "all" || name == target);
                    rendered.push_str(&render_profile_nodes(
                        children,
                        target,
                        section_matches,
                        false,
                    ));
                }
            }
        }
    }
    rendered
}

pub(in crate::services::discord) fn matching_profile_sections(
    raw: &str,
    profile: &str,
) -> Vec<String> {
    let lines: Vec<_> = raw.lines().collect();
    let mut cursor = 0;
    let (nodes, _) = parse_profile_nodes(&lines, &mut cursor, false);
    let target = profile.trim().to_ascii_lowercase();
    nodes
        .iter()
        .map(|node| render_profile_nodes(std::slice::from_ref(node), &target, true, false))
        .filter(|section| !section.trim().is_empty())
        .collect()
}

pub(super) fn compact_blank_lines(raw: &str) -> String {
    let mut compact = String::with_capacity(raw.len());
    let mut previous_blank = false;
    for line in raw.lines() {
        let blank = line.trim().is_empty();
        if !blank || !previous_blank {
            compact.push_str(line);
            compact.push('\n');
        }
        previous_blank = blank;
    }
    compact.trim_end().to_string()
}

pub(super) fn join_complete_sections_with_limit(
    sections: &[String],
    max_chars: usize,
) -> (String, bool) {
    let mut accepted = String::new();
    let mut rendered = String::new();
    for section in sections {
        let mut candidate = accepted.clone();
        candidate.push_str(section);
        let compact = compact_blank_lines(&candidate);
        if compact.chars().count() > max_chars {
            return (rendered, true);
        }
        accepted = candidate;
        rendered = compact;
    }
    (rendered, false)
}
