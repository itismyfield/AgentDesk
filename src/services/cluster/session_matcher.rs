//! SessionMatcher — pure function `(tmux_session) → Option<MatchedChannel>`.
//!
//! Epic #2285 / E1 (issue #2343). Foundational layer for the unified
//! session-bound watcher refactor. This module is intentionally side-effect
//! free: callers pass in the channel directory and optional filesystem-probe
//! callbacks. No I/O, no global state — everything is reproducible from inputs
//! and trivially unit-testable.
//!
//! ## Provider fingerprint
//!
//! Beyond the session name, a matched session must run the *expected provider*
//! inside its tmux pane. `detect_provider_from_pane_command` is the pure
//! helper that maps a pane current-command string (as reported by tmux's
//! `#{pane_current_command}`) to a `ProviderKind`. It uses substring / prefix
//! matching against the provider registry's `binary_name` so Codex CLI version
//! drift (e.g. `codex`, `codex-cli`, `codex_bin_v2`) still maps cleanly.
//!
//! ## What this module does NOT do (deferred to later E-issues)
//!
//! - E2: enumerate tmux sessions / discovery loop.
//! - E3: registry + watcher supervisor.
//! - E4: relay refactor.

use crate::services::session_host::session_temp_path;
use std::collections::BTreeMap;

use crate::domain::provider::naming::tmux_session_prefix;
use crate::services::provider::{
    ProviderKind, parse_provider_and_channel_from_tmux_name, provider_registry,
};

/// A single channel → (agent_id, provider) binding entry. The matcher only
/// needs this minimal projection from the live AgentChannelBindings table.
///
/// `tmux_segment` is the channel **name** used to build the tmux session name
/// When `tmux_segment` is `None` (legacy bindings with only a snowflake), the
/// directory falls back to using `channel_id` as the segment. That preserves
/// existing behavior for callers that haven't been migrated yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelBinding {
    pub channel_id: String,
    pub agent_id: String,
    pub provider: ProviderKind,
    pub tmux_segment: Option<String>,
}

/// In-memory directory of channel bindings. Callers (E2 discovery, the CLI
/// subcommand) build this from the live PG agents table or from yaml config
/// and pass it in. The matcher itself never touches a database.
///
/// The directory is keyed by the **expected session name** for each
/// `(provider, channel_id)` pair — i.e. the *exact* string that
/// [`ProviderKind::build_tmux_session_name`] emits. Long channel ids that get
/// sanitized + prefix-truncated to 44 bytes therefore round-trip through
/// matching without the matcher needing the original (untruncated)
/// `channel_id` to be reconstructible from the tmux session name. Each
/// [`ChannelBinding`] still carries the original `channel_id` for downstream
/// consumers.
///
/// Building the directory fails (returns an [`Err`]) if two distinct bindings
/// hash to the same expected session name; that protects E2 discovery from
/// silently adopting the wrong session when long channel ids collide after
/// truncation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChannelDirectory {
    by_session_name: BTreeMap<String, ChannelBinding>,
}

/// Errors returned when assembling a [`ChannelDirectory`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DirectoryBuildError {
    /// Two bindings produced the same expected session name. The second
    /// channel id is shadowed by the first; callers must dedupe upstream
    /// (e.g. by adding a per-channel nonce when collisions are unavoidable).
    SessionNameCollision {
        expected_session_name: String,
        existing_channel_id: String,
        conflicting_channel_id: String,
    },
}

impl std::fmt::Display for DirectoryBuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SessionNameCollision {
                expected_session_name,
                existing_channel_id,
                conflicting_channel_id,
            } => write!(
                f,
                "session-name collision on {expected_session_name}: \
                 channel ids '{existing_channel_id}' and '{conflicting_channel_id}' \
                 sanitize+truncate to the same tmux session name"
            ),
        }
    }
}

impl std::error::Error for DirectoryBuildError {}

impl ChannelDirectory {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, binding: ChannelBinding) -> Result<(), DirectoryBuildError> {
        let key = expected_session_name_for(
            None,
            &binding.provider,
            binding
                .tmux_segment
                .as_deref()
                .unwrap_or(&binding.channel_id),
        );
        self.insert_name(key, binding)
    }

    pub(crate) fn insert_name(
        &mut self,
        key: String,
        binding: ChannelBinding,
    ) -> Result<(), DirectoryBuildError> {
        if let Some(existing) = self.by_session_name.get(&key) {
            if existing != &binding {
                // Same expected session name but the binding differs in *any*
                // field (channel_id post-truncation collision, provider, or
                // agent_id). Fail closed — silently overwriting would create
                // cross-agent ownership / dispatch / observability corruption.
                return Err(DirectoryBuildError::SessionNameCollision {
                    expected_session_name: key,
                    existing_channel_id: existing.channel_id.clone(),
                    conflicting_channel_id: binding.channel_id.clone(),
                });
            }
        }
        self.by_session_name.insert(key, binding);
        Ok(())
    }

    /// Look up a binding by the **exact** expected tmux session name. This is
    /// what the matcher uses internally.
    pub fn binding_for_session_name(&self, session_name: &str) -> Option<&ChannelBinding> {
        self.by_session_name.get(session_name)
    }
}

fn binding_for_session_or_thread<'a>(
    session_name: &str,
    channels: &'a ChannelDirectory,
) -> Option<(&'a ChannelBinding, String)> {
    if let Some(binding) = channels.binding_for_session_name(session_name) {
        return Some((binding, binding.channel_id.clone()));
    }

    let parsed = parse_provider_and_channel_from_tmux_name(session_name);
    let segment = parsed
        .as_ref()
        .map_or(session_name, |(_, name)| name.as_str());
    let lookup = |name: &str| match &parsed {
        Some((provider, _)) => channels
            .binding_for_session_name(&provider.build_tmux_session_name(name))
            .or_else(|| channels.binding_for_session_name(name))
            .filter(|binding| binding.provider == *provider),
        None => channels.binding_for_session_name(name),
    };
    if let Some(binding) = lookup(segment) {
        return Some((binding, binding.channel_id.clone()));
    }
    let (parent, id) = crate::domain::provider::naming::split_thread_name(segment)?;
    if parsed.is_some() && !segment[parent.len()..].starts_with("-t") {
        return None;
    }
    Some((lookup(parent)?, id.to_string()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchedChannel {
    pub channel_id: String,
    pub agent_id: String,
    pub provider: ProviderKind,
    pub expected_session_name: String,
    pub expected_rollout_path: String,
}

/// Reasons a candidate session was rejected. Returned by
/// [`match_session_detailed`] so the upcoming discovery loop / CLI can emit
/// actionable diagnostics rather than a bare `None`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MatchRejection {
    /// Session name doesn't start with the AgentDesk- prefix at all.
    NotAgentDeskNamed,
    /// Provider segment present but unknown to the registry.
    UnknownProvider(String),
    /// Provider parsed but no binding exists for that session name.
    NoChannelBinding {
        session_name: String,
        provider: ProviderKind,
    },
    /// Pane current command is unavailable (None / empty / whitespace).
    /// Retryable — the supervisor must re-probe the pane before adopting.
    PaneProviderUnknown {
        session_name: String,
        expected: ProviderKind,
    },
    /// The tmux pane is running a different provider than the session name
    /// (and binding) declares — operator-created sessions with the wrong
    /// binary, or stale sessions where the provider has crashed back to a
    /// shell.
    PaneProviderMismatch {
        session_name: String,
        expected: ProviderKind,
        actual_pane_command: String,
        detected: Option<ProviderKind>,
    },
}

/// Result of a single match attempt — either a successful binding or a
/// machine-readable rejection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MatchOutcome {
    Matched(MatchedChannel),
    Rejected(MatchRejection),
}

#[cfg(any(test, feature = "test-support"))]
pub fn match_session(
    session_name: &str,
    pane_current_command: &str,
    channels: &ChannelDirectory,
) -> Option<MatchedChannel> {
    match match_session_detailed(session_name, Some(pane_current_command), channels) {
        MatchOutcome::Matched(matched) => Some(matched),
        MatchOutcome::Rejected(_) => None,
    }
}

/// Pure function with diagnostic detail. `pane_current_command = None` is the
/// audit-only path and never produces [`MatchRejection::PaneProviderMismatch`]
/// — it returns [`MatchRejection::PaneProviderUnknown`] instead so the calling
/// API can decide whether unknown is fatal (live discovery) or acceptable
/// (offline audit).
pub fn match_session_detailed(
    session_name: &str,
    pane_current_command: Option<&str>,
    channels: &ChannelDirectory,
) -> MatchOutcome {
    let Some((binding, channel_id)) = binding_for_session_or_thread(session_name, channels) else {
        if let Some((provider, _)) = parse_provider_and_channel_from_tmux_name(session_name) {
            return MatchOutcome::Rejected(MatchRejection::NoChannelBinding {
                session_name: session_name.to_string(),
                provider,
            });
        }
        let prefix = format!("{}-", tmux_session_prefix());
        if let Some(stripped) = session_name.strip_prefix(&prefix) {
            let provider_segment = stripped.split('-').next().unwrap_or("").to_string();
            return MatchOutcome::Rejected(MatchRejection::UnknownProvider(provider_segment));
        }
        return MatchOutcome::Rejected(MatchRejection::NotAgentDeskNamed);
    };

    let pane_cmd_trimmed = pane_current_command.map(str::trim).unwrap_or("");
    if pane_cmd_trimmed.is_empty() {
        return MatchOutcome::Rejected(MatchRejection::PaneProviderUnknown {
            session_name: session_name.to_string(),
            expected: binding.provider.clone(),
        });
    }

    // Managed-wrapper case: pane shows `agentdesk` because we foregrounded a
    // tmux-wrapper subcommand. The provider lives as a child process. Trust
    // the session-name-encoded provider (which by construction equals the
    // binding provider — we already looked the binding up by exact name).
    if !is_agentdesk_managed_wrapper_command(pane_cmd_trimmed) {
        let detected = detect_provider_from_pane_command(pane_cmd_trimmed);
        if detected.as_ref() != Some(&binding.provider) {
            return MatchOutcome::Rejected(MatchRejection::PaneProviderMismatch {
                session_name: session_name.to_string(),
                expected: binding.provider.clone(),
                actual_pane_command: pane_cmd_trimmed.to_string(),
                detected,
            });
        }
    }

    MatchOutcome::Matched(MatchedChannel {
        channel_id,
        agent_id: binding.agent_id.clone(),
        provider: binding.provider.clone(),
        expected_session_name: session_name.to_string(),
        expected_rollout_path: expected_rollout_path_for(session_name),
    })
}

/// `agent_id` is not used by the current naming convention — sessions are
/// identified by `(provider, channel_id)`. It is accepted as a parameter for
/// forward-compatibility (and for symmetry with [`MatchedChannel`]); callers
/// may pass `None` when only the session name is needed.
pub fn expected_session_name_for(
    _agent_id: Option<&str>,
    provider: &ProviderKind,
    channel_id: &str,
) -> String {
    provider.build_tmux_session_name(channel_id)
}

/// The expected rollout / jsonl file path that AgentDesk's session wrapper
/// writes for the given session. Today both Claude and Codex wrappers route
/// their structured stream through the same `session_temp_path(session, "jsonl")`
/// location, so this is provider-independent.
pub fn expected_rollout_path_for(session_name: &str) -> String {
    #[cfg(unix)]
    {
        session_temp_path(session_name, "jsonl")
    }
    #[cfg(not(unix))]
    {
        format!(
            "{}/agentdesk-{}.jsonl",
            std::env::temp_dir().display(),
            session_name
        )
    }
}

/// Detect a provider from a tmux pane's current-command string (as reported by
/// `tmux display-message -p '#{pane_current_command}'`).
///
/// Matching is case-insensitive and uses the provider registry's `binary_name`
/// as the seed. We accept:
///
/// - exact match against the binary name (`codex` → Codex),
/// - prefix match with a `-` / `_` / `.` separator (`codex-cli`, `codex_v2`),
/// - absolute-path basename matching (`/path/to/codex` → Codex).
///
/// This is deliberately permissive so that *future* Codex / Claude CLI version
/// drift (renamed shims, vendored binary names) keeps matching without code
/// changes — the registry stays the single source of truth.
///
/// **Important**: AgentDesk-managed panes foreground the `agentdesk` tmux
/// wrapper (a tmux-wrapper / codex-tmux-wrapper
/// subcommand), so `#{pane_current_command}` reports `agentdesk` rather than
/// the provider binary even though the provider is alive as a child process.
/// Use [`is_agentdesk_managed_wrapper_command`] to detect that case before
/// rejecting on provider mismatch.
pub fn detect_provider_from_pane_command(pane_cmd: &str) -> Option<ProviderKind> {
    let cmd = pane_cmd.trim();
    if cmd.is_empty() {
        return None;
    }
    let lower = cmd.to_ascii_lowercase();

    // Use the leaf basename (after the last '/') to ignore absolute paths.
    let leaf = lower.rsplit('/').next().unwrap_or(lower.as_str());

    for entry in provider_registry() {
        let bin = entry.capabilities.binary_name;
        if leaf == bin {
            return ProviderKind::from_str(entry.id);
        }
        // bin- / bin_ / bin. prefix matches: `codex-cli`, `codex_v2`, `codex.sh`.
        if leaf.starts_with(bin) {
            let next = leaf.as_bytes().get(bin.len()).copied();
            match next {
                None => return ProviderKind::from_str(entry.id),
                Some(b) if b == b'-' || b == b'_' || b == b'.' => {
                    return ProviderKind::from_str(entry.id);
                }
                _ => {}
            }
        }
    }
    None
}

/// Returns true when the pane current command looks like the AgentDesk binary
/// itself — i.e. the pane is running one of the managed tmux-wrapper
/// subcommands (`tmux-wrapper`, `codex-tmux-wrapper`,
/// etc.). In that case the pane's *foreground* process is a wrapper and the
/// provider lives as a child; the matcher trusts the session-name-encoded
/// provider for these.
pub fn is_agentdesk_managed_wrapper_command(pane_cmd: &str) -> bool {
    let cmd = pane_cmd.trim();
    if cmd.is_empty() {
        return false;
    }
    let lower = cmd.to_ascii_lowercase();
    let leaf = lower.rsplit('/').next().unwrap_or(lower.as_str());
    leaf == "agentdesk" || leaf.starts_with("agentdesk-") || leaf.starts_with("agentdesk.")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(channel_id: &str, agent_id: &str, provider: ProviderKind) -> ChannelBinding {
        ChannelBinding {
            channel_id: channel_id.to_string(),
            agent_id: agent_id.to_string(),
            provider,
            tmux_segment: None,
        }
    }

    impl ChannelDirectory {
        pub(in crate::services::cluster) fn from_bindings<I>(bindings: I) -> Self
        where
            I: IntoIterator<Item = ChannelBinding>,
        {
            let mut directory = Self::new();
            for binding in bindings {
                let key = expected_session_name_for(
                    None,
                    &binding.provider,
                    binding
                        .tmux_segment
                        .as_deref()
                        .unwrap_or(&binding.channel_id),
                );
                directory.by_session_name.insert(key, binding);
            }
            directory
        }
    }

    #[test]
    fn match_session_happy_claude() {
        let channel = "agent-channel-cc";
        let session = ProviderKind::Claude.build_tmux_session_name(channel);
        let original = binding(channel, "agent-a3061", ProviderKind::Claude);
        let rival = binding(channel, "agent-rival", ProviderKind::Claude);
        let mut directory = ChannelDirectory::new();
        directory.insert(original.clone()).unwrap();
        assert!(matches!(
            directory.insert(rival.clone()),
            Err(DirectoryBuildError::SessionNameCollision { .. })
        ));
        assert_eq!(
            directory,
            ChannelDirectory::from_bindings([rival, original])
        );
        assert!(matches!(
            match_session_detailed(&session, Some("codex"), &directory),
            MatchOutcome::Rejected(MatchRejection::PaneProviderMismatch { .. })
        ));
        assert!(matches!(
            match_session_detailed(&session, None, &directory),
            MatchOutcome::Rejected(MatchRejection::PaneProviderUnknown { .. })
        ));
        let matched = match_session(&session, "claude", &directory).expect("should match");
        assert_eq!(matched.channel_id, channel);
        assert_eq!(matched.agent_id, "agent-a3061");
        assert_eq!(matched.provider, ProviderKind::Claude);
        assert_eq!(matched.expected_session_name, session);
        assert!(!matched.expected_rollout_path.is_empty());
        assert!(matched.expected_rollout_path.ends_with(".jsonl"));
    }

    #[test]
    fn plain_tmux_names_require_an_exact_channel_binding() {
        let mut directory = ChannelDirectory::new();
        directory
            .insert_name(
                "스마트홈-cc".into(),
                binding("42", "agent", ProviderKind::Claude),
            )
            .unwrap();
        let channel = |name: &str| match_session(name, "claude", &directory).map(|m| m.channel_id);
        assert_eq!(channel("스마트홈-cc").as_deref(), Some("42"));
        assert_eq!(
            ["스마트홈-cc-2", "스마트홈-cc-1504455726595051591"].map(channel),
            [None, None]
        );
    }

    #[test]
    fn match_session_thread_suffix_uses_parent_binding_and_thread_channel() {
        let parent = "adk-cc";
        let parent_id = "100000000000000053";
        let thread_id = "1504455726595051591";
        let session =
            ProviderKind::Claude.build_tmux_session_name(&format!("{parent}-t{thread_id}"));
        let directory = ChannelDirectory::from_bindings([ChannelBinding {
            channel_id: parent_id.to_string(),
            agent_id: "project-agentdesk".to_string(),
            provider: ProviderKind::Claude,
            tmux_segment: Some(parent.to_string()),
        }]);

        let parent_session = ProviderKind::Claude.build_tmux_session_name(parent);
        assert_eq!(
            (parent_session.as_str(), session.as_str()),
            (
                "AgentDesk-claude-adk-cc",
                "AgentDesk-claude-adk-cc-t1504455726595051591"
            )
        );
        let parent_match =
            match_session(&parent_session, "claude", &directory).expect("parent match");
        assert!(
            parent_match.channel_id == parent_id,
            "parent session returned the wrong channel"
        );

        for (name, expected) in [
            ("AgentDesk-claude-adk-cc", parent_id),
            ("AgentDesk-claude-adk-cc-t1504455726595051591", thread_id),
        ] {
            let legacy = match_session(name, "claude", &directory).unwrap();
            assert_eq!(legacy.channel_id, expected);
            assert_eq!(legacy.expected_session_name, name);
        }
        assert!(match_session("AgentDesk-codex-adk-cc", "agentdesk", &directory).is_none());
        assert!(
            match_session(
                "AgentDesk-claude-adk-cc-1504455726595051591",
                "claude",
                &directory
            )
            .is_none()
        );
        let matched = match_session(&session, "claude", &directory).expect("thread match");

        assert!(
            matched.channel_id == thread_id,
            "thread session returned the wrong channel"
        );
        assert_eq!(matched.agent_id, "project-agentdesk");
        assert_eq!(matched.provider, ProviderKind::Claude);
        assert!(
            matched.expected_session_name == session,
            "thread match returned the wrong session name"
        );
    }
}
