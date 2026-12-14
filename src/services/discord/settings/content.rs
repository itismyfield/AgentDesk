use super::*;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Debug)]
struct RolePromptCacheEntry {
    modified: Option<SystemTime>,
    len: u64,
    content: LoadedPrompt,
}

static ROLE_PROMPT_CACHE: OnceLock<Mutex<HashMap<PathBuf, RolePromptCacheEntry>>> = OnceLock::new();

const TRUNCATION_MARKER: &str = "\n[... truncated]";

#[derive(Clone, Debug)]
pub(in crate::services::discord) struct LoadedPrompt {
    pub text: String,
    pub truncated: bool,
}

fn cap_prompt(mut text: String, path: &Path, max_chars: usize) -> LoadedPrompt {
    let truncated = text.chars().nth(max_chars).is_some();
    if truncated {
        let limit = max_chars - TRUNCATION_MARKER.len();
        let (end, _) = text.char_indices().nth(limit).expect("over-budget prompt");
        text.truncate(end);
        text.push_str(TRUNCATION_MARKER);
        tracing::warn!(path = %path.display(), max_chars, "prompt exceeded character budget");
    }
    LoadedPrompt { text, truncated }
}

impl RoleBinding {
    pub(in crate::services::discord) fn inspection_prompt(&self) -> Option<LoadedPrompt> {
        let (path, _) = resolve_role_prompt_path(Path::new(&self.prompt_file))?;
        read_role_prompt(&path)
    }

    pub(in crate::services::discord) fn inspection_peer_guidance(&self) -> Option<String> {
        render_peer_agent_guidance_with_cache(&self.role_id, false)
    }
}

pub fn load_role_prompt(binding: &RoleBinding) -> Option<String> {
    load_role_prompt_with_status(binding).map(|prompt| prompt.text)
}

pub(in crate::services::discord) fn load_role_prompt_with_status(
    binding: &RoleBinding,
) -> Option<LoadedPrompt> {
    let prompt_path = Path::new(&binding.prompt_file);
    let (resolved_path, metadata) = resolve_role_prompt_path(prompt_path)?;
    let modified = metadata.modified().ok();
    let len = metadata.len();

    let cache = ROLE_PROMPT_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(entry) = guard.get(&resolved_path)
        && entry.modified == modified
        && entry.len == len
    {
        return Some(entry.content.clone());
    }

    let content = read_role_prompt(&resolved_path)?;
    if let Ok(mut guard) = cache.lock() {
        guard.insert(
            resolved_path,
            RolePromptCacheEntry {
                modified,
                len,
                content: content.clone(),
            },
        );
    }
    Some(content)
}

pub fn read_canon_prompt(
    path: &Path,
    layer: &str,
    provider: &str,
) -> Option<(String, Option<SystemTime>)> {
    let (path, metadata) = resolve_role_prompt_path(path)?;
    let content = if layer == "shared_agent_rules" {
        read_shared_prompt_for_profile(&path, provider)?
    } else {
        read_role_prompt(&path)?.text
    };
    Some((content, metadata.modified().ok()))
}

fn read_role_prompt(path: &Path) -> Option<LoadedPrompt> {
    Some(cap_prompt(fs::read_to_string(path).ok()?, path, 12_000))
}

fn resolve_role_prompt_path(prompt_path: &Path) -> Option<(PathBuf, fs::Metadata)> {
    match fs::metadata(prompt_path) {
        Ok(metadata) if metadata.is_file() => Some((prompt_path.to_path_buf(), metadata)),
        _ => {
            let fallback = legacy_prompt_fallback_path(prompt_path)?;
            let metadata = fs::metadata(&fallback).ok()?;
            metadata.is_file().then_some((fallback, metadata))
        }
    }
}

pub(super) fn legacy_prompt_fallback_path(path: &Path) -> Option<PathBuf> {
    let mut rewritten = PathBuf::new();
    let mut replaced = false;

    for component in path.components() {
        match component {
            Component::Normal(name) if name == "role-context" => {
                rewritten.push("agents");
                replaced = true;
            }
            other => rewritten.push(other.as_os_str()),
        }
    }

    replaced.then_some(rewritten)
}

#[cfg(test)]
mod role_prompt_cache_tests {
    use super::*;
    use crate::domain::memory::ResolvedMemorySettings;

    fn binding(path: &Path) -> RoleBinding {
        RoleBinding {
            role_id: "role-cache-test".to_string(),
            prompt_file: path.display().to_string(),
            provider: None,
            model: None,
            reasoning_effort: None,
            peer_agents_enabled: false,
            memory: ResolvedMemorySettings::default(),
        }
    }

    #[test]
    fn system_prompt_inspection_does_not_populate_role_or_peer_caches() {
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        let path = root.path().join("inspection-role.md");
        fs::write(&path, "uncached role content").unwrap();
        let mut binding = binding(&path);
        binding.role_id = format!("inspection-{}", root.path().display());
        assert_eq!(
            binding
                .inspection_prompt()
                .as_ref()
                .map(|prompt| prompt.text.as_str()),
            Some("uncached role content")
        );
        assert!(
            ROLE_PROMPT_CACHE
                .get()
                .is_none_or(|cache| !cache.lock().unwrap().contains_key(&path))
        );
        assert_eq!(binding.inspection_peer_guidance(), None);
        assert!(
            !peer_guidance_cache()
                .lock()
                .unwrap()
                .entries
                .contains_key(&binding.role_id)
        );
        assert_eq!(
            load_role_prompt(&binding).as_deref(),
            Some("uncached role content")
        );
        assert!(
            ROLE_PROMPT_CACHE
                .get()
                .unwrap()
                .lock()
                .unwrap()
                .contains_key(&path)
        );
    }

    #[test]
    fn role_prompt_cache_invalidates_when_file_changes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("role.md");
        fs::write(&path, "v1").unwrap();

        assert_eq!(load_role_prompt(&binding(&path)).as_deref(), Some("v1"));
        std::thread::sleep(std::time::Duration::from_millis(5));
        fs::write(&path, "v2 with different len").unwrap();

        assert_eq!(
            load_role_prompt(&binding(&path)).as_deref(),
            Some("v2 with different len")
        );
    }
}

/// Profile-aware loader for the shared agent rules.
///
/// `_shared.prompt.md` may be partitioned with HTML-comment markers so that
/// review/headless dispatches strip out heavy "full" sections at load time:
///
/// ```text
/// <!-- profile: all -->          # always included (omit marker for same effect)
/// ...
/// <!-- /profile -->
/// <!-- profile: full -->         # only when profile == "full"
/// ...
/// <!-- /profile -->
/// <!-- profile: review-lite -->  # only when profile == "review-lite"
/// ...
/// <!-- /profile -->
/// <!-- profile: headless -->     # only when profile == "headless"
/// ...
/// <!-- /profile -->
/// ```
///
/// Files without any markers behave exactly like before (whole content kept).
pub fn load_shared_prompt_for_profile(profile: &str) -> Option<String> {
    load_shared_prompt_with_bindings(profile, std::convert::identity).map(|prompt| prompt.text)
}

pub(in crate::services::discord) fn load_shared_prompt_with_bindings(
    profile: &str,
    render_section: impl Fn(String) -> String,
) -> Option<LoadedPrompt> {
    let path_str = agentdesk_config::load_shared_prompt_path().or_else(|| {
        if org_schema::org_schema_exists() {
            org_schema::load_shared_prompt_path()
        } else {
            None
        }
    })?;

    read_profile_prompt(Path::new(&path_str), profile, 12_000, render_section)
}

fn read_shared_prompt_for_profile(path: &Path, profile: &str) -> Option<String> {
    read_profile_prompt(path, profile, 12_000, std::convert::identity).map(|prompt| prompt.text)
}

pub(in crate::services::discord) fn read_profile_prompt(
    path: &Path,
    profile: &str,
    max_chars: usize,
    render_section: impl Fn(String) -> String,
) -> Option<LoadedPrompt> {
    let raw = fs::read_to_string(path).ok()?;
    let sections: Vec<_> = matching_profile_sections(&raw, profile)
        .into_iter()
        .map(render_section)
        .collect();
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

fn matching_profile_sections(raw: &str, profile: &str) -> Vec<String> {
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

fn compact_blank_lines(raw: &str) -> String {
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

fn join_complete_sections_with_limit(sections: &[String], max_chars: usize) -> (String, bool) {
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

/// Strip `<!-- profile: X -->` ... `<!-- /profile -->` blocks whose `X` does not
/// match `profile` (case-insensitive). Blocks tagged `all`, untagged content, and
/// matching blocks are preserved. Marker lines for balanced sections are removed
/// for clean output. Unbalanced sections keep their marker lines so malformed input
/// is not silently discarded.
#[cfg(test)]
fn strip_non_matching_profile_sections(raw: &str, profile: &str) -> String {
    let sections = matching_profile_sections(raw, profile);
    compact_blank_lines(&sections.concat())
}

#[cfg(test)]
mod shared_prompt_profile_tests {
    use super::*;

    const SAMPLE: &str = "head\n\
        <!-- profile: all -->\n\
        always\n\
        <!-- /profile -->\n\
        <!-- profile: full -->\n\
        only-full\n\
        <!-- /profile -->\n\
        <!-- profile: review-lite -->\n\
        only-review\n\
        <!-- /profile -->\n\
        <!-- profile: headless -->\n\
        only-headless\n\
        <!-- /profile -->\n\
        tail\n";

    #[test]
    fn profiles_keep_only_all_unmarked_and_matching_sections() {
        let full = strip_non_matching_profile_sections(SAMPLE, "full");
        assert!(full.contains("always"));
        assert!(full.contains("only-full"));
        assert!(!full.contains("only-review"));
        assert!(!full.contains("only-headless"));
        assert!(full.contains("head"));
        assert!(full.contains("tail"));
        assert!(!full.contains("<!-- profile:"));

        let review = strip_non_matching_profile_sections(SAMPLE, "review-lite");
        assert!(review.contains("always"));
        assert!(review.contains("only-review"));
        assert!(!review.contains("only-full"));

        let headless = strip_non_matching_profile_sections(SAMPLE, "headless");
        assert!(headless.contains("always"));
        assert!(headless.contains("only-headless"));
        assert!(!headless.contains("only-full"));
    }

    #[test]
    fn unclosed_nonmatching_section_preserves_its_content() {
        let raw = "before\n<!-- profile: full -->\nUNFINISHED FULL\ntail\n";
        let out = strip_non_matching_profile_sections(raw, "headless");
        assert_eq!(out, "before\n<!-- profile: full -->\nUNFINISHED FULL\ntail");
    }

    #[test]
    fn nested_close_restores_outer_profile_state() {
        let raw = "<!-- profile: full -->\nouter-start\n\
                   <!-- profile: headless -->\ninner-headless\n<!-- /profile -->\n\
                   OUTER FULL TAIL\n<!-- /profile -->\n";
        let headless = strip_non_matching_profile_sections(raw, "headless");
        assert!(!headless.contains("outer-start"));
        assert!(!headless.contains("inner-headless"));
        assert!(!headless.contains("OUTER FULL TAIL"));
        let full = strip_non_matching_profile_sections(raw, "full");
        assert!(full.contains("outer-start"));
        assert!(!full.contains("inner-headless"));
        assert!(full.contains("OUTER FULL TAIL"));
    }

    #[test]
    fn unclosed_outer_section_preserves_nested_nonmatching_content() {
        let raw = "<!-- profile: full -->\nouter-start\n\
                   <!-- profile: headless -->\ninner-headless\n<!-- /profile -->\n\
                   UNFINISHED OUTER TAIL\n";
        let review = strip_non_matching_profile_sections(raw, "review-lite");
        assert!(review.contains("<!-- profile: full -->"));
        assert!(review.contains("outer-start"));
        assert!(review.contains("<!-- profile: headless -->"));
        assert!(review.contains("inner-headless"));
        assert!(review.contains("<!-- /profile -->"));
        assert!(review.contains("UNFINISHED OUTER TAIL"));
    }

    #[test]
    fn compaction_collapses_two_or_more_blank_lines_to_one() {
        assert_eq!(compact_blank_lines("alpha\n\n\n\nbeta\n"), "alpha\n\nbeta");
    }

    #[test]
    fn character_limit_keeps_only_complete_profile_sections() {
        let first = format!(
            "<!-- profile: all -->\n{}\nFIRST SECTION END\n<!-- /profile -->\n",
            "a".repeat(40)
        );
        let second = format!(
            "<!-- profile: full -->\nSECOND SECTION START\n{}\nSECOND SECTION END\n<!-- /profile -->\n",
            "b".repeat(80)
        );
        let sections = matching_profile_sections(&(first + &second), "full");
        let first_only = compact_blank_lines(&sections[0]);
        let (out, truncated) =
            join_complete_sections_with_limit(&sections, first_only.chars().count() + 1);

        assert!(truncated);
        assert_eq!(out, first_only);
        assert!(out.contains("FIRST SECTION END"));
        assert!(!out.contains("SECOND SECTION START"));
        assert!(!out.contains("SECOND SECTION END"));
    }
}

pub fn load_review_tuning_guidance() -> Option<String> {
    load_review_tuning_guidance_with_status().map(|prompt| prompt.text)
}

pub(in crate::services::discord) fn load_review_tuning_guidance_with_status() -> Option<LoadedPrompt>
{
    let root = runtime_store::agentdesk_root()?;
    let path = root.join("runtime").join("review-tuning-guidance.txt");
    let text = fs::read_to_string(&path).ok()?;
    (!text.trim().is_empty()).then(|| cap_prompt(text, &path, 2_000))
}

/// Cache peer guidance by role and the installed config snapshot.
fn peer_guidance_cache() -> &'static std::sync::Mutex<PeerGuidanceCacheState> {
    static CELL: std::sync::OnceLock<std::sync::Mutex<PeerGuidanceCacheState>> =
        std::sync::OnceLock::new();
    CELL.get_or_init(|| std::sync::Mutex::new(PeerGuidanceCacheState::default()))
}

#[derive(Default)]
struct PeerGuidanceCacheState {
    fingerprint: Option<PeerSourceFingerprint>,
    /// (role_id → cached rendering). `None` means "no peers for this role".
    entries: std::collections::HashMap<String, Option<String>>,
}

#[derive(Clone, Debug)]
struct PeerSourceFingerprint {
    snapshot: Option<std::sync::Arc<crate::config::Config>>,
    path: Option<PathBuf>,
    modified: Option<SystemTime>,
}

impl PartialEq for PeerSourceFingerprint {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
            && self.modified == other.modified
            && match (&self.snapshot, &other.snapshot) {
                (Some(left), Some(right)) => std::sync::Arc::ptr_eq(left, right),
                (None, None) => true,
                _ => false,
            }
    }
}

impl Eq for PeerSourceFingerprint {}

fn current_peer_source_fingerprint() -> PeerSourceFingerprint {
    let snapshot = crate::config::snapshot();
    let path = if snapshot.is_some() {
        None
    } else {
        crate::config::runtime_root().map(|root| crate::config::config_path::config_path_in(&root))
    };
    let modified = path.as_ref().and_then(|path| {
        fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .ok()
    });
    PeerSourceFingerprint {
        snapshot,
        path,
        modified,
    }
}

/// #2663: test-only helper to drop the peer guidance cache between scenarios.
#[cfg(test)]
#[allow(dead_code)] // #3034: test cache-reset helper; no active test caller currently.
pub(in crate::services::discord) fn invalidate_peer_guidance_cache_for_tests() {
    let mut guard = peer_guidance_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = PeerGuidanceCacheState::default();
}

pub fn render_peer_agent_guidance(current_role_id: &str) -> Option<String> {
    render_peer_agent_guidance_with_cache(current_role_id, true)
}

pub(in crate::services::discord) fn render_secretary_delegation(
    channel_id: ChannelId,
    current_role_id: Option<&str>,
) -> Option<String> {
    // Resolve channel membership and peers from the same live config.
    let config = crate::config::snapshot()?;
    if !config
        .discord
        .secretary_channels
        .iter()
        .any(|id| id.trim().parse::<u64>().ok() == Some(channel_id.get()))
    {
        return None;
    }

    let mut lines = vec![
        "[Secretary Delegation]".to_string(),
        "Answer simple in-role requests directly. For specialist work, choose a configured mailbox by role and keywords without asking the user to pick or approve the recipient.".to_string(),
        r#"Specialist: `POST /api/agents/{id}/handoff` with `{"from_agent_id": "<your agent ID>", "prompt": "<task, result, and constraints>", "channel_kind": "cc", "delegation": true}`. Use `cc` for Claude or `cdx` for Codex."#.to_string(),
        "The server posts delegation cards. Report failed handoffs.".to_string(),
    ];
    if let Some(role_id) = current_role_id {
        lines.push(format!("Use `{role_id}` as `from_agent_id`."));
    }
    let can_open_worker = |role_id: &str| {
        crate::services::agents::delegation::thread_worker::parent_provider(
            &config, channel_id, role_id,
        )
        .is_some_and(|provider| provider.is_supported())
    };
    if let Some(role_id) = current_role_id.filter(|role_id| can_open_worker(role_id)) {
        let body = serde_json::json!({
            "from_agent_id": role_id,
            "prompt": "<task and only authorized context>",
            "delegation": true,
            "thread_parent_id": channel_id.to_string(),
            "origin_id": "<unique task ID>",
        });
        lines.push(format!(
            "If no specialist fits, delegate substantial in-role work to a same-role \
             thread worker: `POST /api/agents/{role_id}/handoff` with `{body}`. \
             Set `X-Channel-Id: {channel_id}`. Omit other fields and reuse the same `origin_id` on retry."
        ));
    } else {
        lines.push("If no specialist fits, handle the request within your role.".to_string());
    }
    let mut peers = agentdesk_config::peer_agents_from_config(&config);
    peers.retain(|agent| Some(agent.role_id.as_str()) != current_role_id);
    if peers.is_empty() {
        lines.push("No peer agents are listed.".to_string());
    } else {
        lines.push("Available peer agents:".to_string());
        append_peer_agent_list(&mut lines, peers, true);
    }
    Some(lines.join("\n"))
}

fn render_peer_agent_guidance_with_cache(current_role_id: &str, memoize: bool) -> Option<String> {
    // Reuse a rendering only while its captured config is still installed.
    let fingerprint = current_peer_source_fingerprint();
    if memoize {
        let guard = peer_guidance_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.fingerprint.as_ref() == Some(&fingerprint) {
            if let Some(entry) = guard.entries.get(current_role_id) {
                return entry.clone();
            }
        }
    }

    let configured_peers = match fingerprint.snapshot.as_deref() {
        Some(config) => agentdesk_config::peer_agents_from_config(config),
        None => agentdesk_config::load_peer_agents(),
    };
    let peers: Vec<PeerAgentInfo> = configured_peers
        .into_iter()
        .filter(|agent| agent.role_id != current_role_id)
        .collect();
    if peers.is_empty() {
        if memoize {
            let mut guard = peer_guidance_cache()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.fingerprint.as_ref() != Some(&fingerprint) {
                guard.fingerprint = Some(fingerprint);
                guard.entries.clear();
            }
            guard.entries.insert(current_role_id.to_string(), None);
        }
        return None;
    }

    let mut lines = vec![
        "[Peer Agent Directory]".to_string(),
        "Other specialist agents work in this AgentDesk. For requests mostly outside your scope:".to_string(),
        "1. Name 1-2 peer agents that fit better and why.".to_string(),
        "2. Ask \"해당 에이전트에게 전달할까요?\" and wait for approval.".to_string(),
        "3. On approval, call `agentdesk send-to-agent --from <self> --to <peer> --message \"...\" --expect-reply <true|false> [--channel-kind cc|cdx]` to forward context via the announce bot so the peer intake_gate can trigger. Use `true` when a reply is needed, otherwise `false`.".to_string(),
        "If the user wants your perspective anyway, answer within your scope and note the handoff option.".to_string(),
        String::new(),
        "Available peer agents:".to_string(),
    ];
    append_peer_agent_list(&mut lines, peers, false);

    let rendered = lines.join("\n");
    // A new snapshot invalidates all role renderings.
    if memoize {
        let mut guard = peer_guidance_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.fingerprint.as_ref() != Some(&fingerprint) {
            guard.fingerprint = Some(fingerprint);
            guard.entries.clear();
        }
        guard
            .entries
            .insert(current_role_id.to_string(), Some(rendered.clone()));
    }
    Some(rendered)
}

fn append_peer_agent_list(lines: &mut Vec<String>, peers: Vec<PeerAgentInfo>, include_ids: bool) {
    for peer in peers {
        let keywords = if peer.keywords.is_empty() {
            String::new()
        } else {
            let short = peer.keywords.iter().take(4).cloned().collect::<Vec<_>>();
            format!(" — best for: {}", short.join(", "))
        };
        let label = if peer.identity_label.is_empty() {
            peer.role_id.clone()
        } else {
            peer.identity_label.clone()
        };
        let id = if include_ids {
            format!(" [id: {}]", peer.role_id)
        } else {
            String::new()
        };
        lines.push(format!("- {label} ({}){id}{keywords}", peer.display_name));
    }
}

pub fn channel_upload_dir(channel_id: ChannelId) -> Option<std::path::PathBuf> {
    discord_uploads_root().map(|p| p.join(channel_id.get().to_string()))
}

pub fn cleanup_old_uploads(max_age: Duration) {
    let Some(root) = discord_uploads_root() else {
        return;
    };
    if !root.exists() {
        return;
    }

    let now = SystemTime::now();
    let Ok(channels) = fs::read_dir(&root) else {
        return;
    };

    for ch in channels.filter_map(|e| e.ok()) {
        let ch_path = ch.path();
        if !ch_path.is_dir() {
            continue;
        }

        let Ok(files) = fs::read_dir(&ch_path) else {
            continue;
        };

        for f in files.filter_map(|e| e.ok()) {
            let f_path = f.path();
            if !f_path.is_file() {
                continue;
            }

            let should_delete = fs::metadata(&f_path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|mtime| now.duration_since(mtime).ok())
                .map(|age| age >= max_age)
                .unwrap_or(false);

            if should_delete {
                let _ = fs::remove_file(&f_path);
            }
        }

        if fs::read_dir(&ch_path)
            .ok()
            .map(|mut it| it.next().is_none())
            .unwrap_or(false)
        {
            let _ = fs::remove_dir(&ch_path);
        }
    }
}

pub fn cleanup_channel_uploads(channel_id: ChannelId) {
    if let Some(dir) = channel_upload_dir(channel_id) {
        let _ = fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
#[path = "content_snapshot_tests.rs"]
mod snapshot_tests;
