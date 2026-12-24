use crate::services::session_host::session_temp_path;
use std::collections::BTreeMap;

use crate::domain::provider::naming::tmux_session_prefix;
use crate::services::provider::{
    ProviderKind, parse_provider_and_channel_from_tmux_name, provider_registry,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelBinding {
    pub channel_id: String,
    pub agent_id: String,
    pub provider: ProviderKind,
    pub tmux_segment: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChannelDirectory {
    by_session_name: BTreeMap<String, ChannelBinding>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DirectoryBuildError {
    SessionNameCollision {
        expected_session_name: String,
        existing_channel_id: String,
        conflicting_channel_id: String,
    },
}

impl ChannelDirectory {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, binding: ChannelBinding) -> Result<(), DirectoryBuildError> {
        let key = expected_session_name_for(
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

    let (parent, id) = crate::domain::provider::naming::legacy_thread_parts(session_name)?;
    let binding = channels.binding_for_session_name(parent)?;
    let (_, segment) = parse_provider_and_channel_from_tmux_name(parent)?;
    if segment.is_empty() || binding.provider.build_tmux_session_name(&segment) != parent {
        return None;
    }
    Some((binding, id.to_string()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchedChannel {
    pub channel_id: String,
    pub agent_id: String,
    pub provider: ProviderKind,
    pub expected_session_name: String,
    pub expected_rollout_path: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MatchRejection {
    NotAgentDeskNamed,
    UnknownProvider(String),
    NoChannelBinding {
        session_name: String,
        provider: ProviderKind,
    },
    PaneProviderUnknown {
        session_name: String,
        expected: ProviderKind,
    },
    PaneProviderMismatch {
        session_name: String,
        expected: ProviderKind,
        actual_pane_command: String,
        detected: Option<ProviderKind>,
    },
}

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

pub fn expected_session_name_for(provider: &ProviderKind, channel_id: &str) -> String {
    provider.build_tmux_session_name(channel_id)
}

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

pub fn detect_provider_from_pane_command(pane_cmd: &str) -> Option<ProviderKind> {
    let cmd = pane_cmd.trim();
    if cmd.is_empty() {
        return None;
    }
    let lower = cmd.to_ascii_lowercase();

    let leaf = lower.rsplit('/').next().unwrap_or(lower.as_str());

    for entry in provider_registry() {
        let bin = entry.capabilities.binary_name;
        if leaf == bin {
            return ProviderKind::from_str(entry.id);
        }
        if leaf.starts_with(bin) {
            let next = leaf.as_bytes().get(bin.len()).copied();
            match next {
                Some(b) if b == b'-' || b == b'_' || b == b'.' => {
                    return ProviderKind::from_str(entry.id);
                }
                _ => {}
            }
        }
    }
    None
}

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
            ["스마트홈-cc-2", "스마트홈-cc-1504559172420000000"].map(channel),
            [None, None]
        );
    }

    #[test]
    fn match_session_thread_suffix_uses_parent_binding_and_thread_channel() {
        let parent = "adk-cc";
        let parent_id = "100000000000000053";
        let thread_id = "1504559172420000000";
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
                "AgentDesk-claude-adk-cc-t1504559172420000000"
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
            ("AgentDesk-claude-adk-cc-t1504559172420000000", thread_id),
        ] {
            let legacy = match_session(name, "claude", &directory).unwrap();
            assert_eq!(legacy.channel_id, expected);
            assert_eq!(legacy.expected_session_name, name);
        }
        assert!(match_session("AgentDesk-codex-adk-cc", "agentdesk", &directory).is_none());
        assert!(
            match_session(
                "AgentDesk-claude-adk-cc-1504559172420000000",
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
