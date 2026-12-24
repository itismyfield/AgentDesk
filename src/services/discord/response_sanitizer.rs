//! Outbound response sanitizer for AgentDesk-owned hidden context.

use crate::domain::memory_guidance;

#[path = "subagent_notification_card.rs"]
pub mod subagent_notification_card;

pub(in crate::services) use crate::services::tui_prompt_dedupe::starts_with_xmlish_tag;

const TUI_IDLE_RESPONSE_CHROME_PREFIXES: &[&str] = &[
    "No response requested.",
    "Continue from where you left off.",
];

pub const RUNTIME_GUIDE_HEADER: &str = "[AgentDesk Runtime Guide]";

#[derive(Clone, Copy)]
pub enum PromptSection {
    Base,
    Compression,
    Rules,
    Api,
    Memory,
    Peers,
    ReviewRules,
    ReviewTuning,
    LiteChannelRules,
    SharedAgentRules,
    RoleBinding,
    LongtermMemory,
    SecretaryPolicy,
    SecretaryDelegation,
    ToolOutputEfficiency,
    RuntimeGuide,
}

impl PromptSection {
    pub fn boundary(self) -> (&'static str, &'static str) {
        match self {
            Self::Base => ("<adk:base>", "</adk:base>"),
            Self::Compression => ("<adk:compression>", "</adk:compression>"),
            Self::Rules => ("<adk:rules>", "</adk:rules>"),
            Self::Api => ("<adk:api>", "</adk:api>"),
            Self::Memory => memory_guidance::BOUNDARY,
            Self::Peers => ("<adk:peers>", "</adk:peers>"),
            Self::ReviewRules => ("<adk:review-rules>", "</adk:review-rules>"),
            Self::ReviewTuning => ("<adk:review-tuning>", "</adk:review-tuning>"),
            Self::LiteChannelRules => ("<adk:lite-channel-rules>", "</adk:lite-channel-rules>"),
            Self::SharedAgentRules => ("<adk:shared-agent-rules>", "</adk:shared-agent-rules>"),
            Self::RoleBinding => ("<adk:channel-role-binding>", "</adk:channel-role-binding>"),
            Self::LongtermMemory => ("<adk:longterm-memory>", "</adk:longterm-memory>"),
            Self::SecretaryPolicy => ("<adk:secretary-policy>", "</adk:secretary-policy>"),
            Self::SecretaryDelegation => {
                ("<adk:secretary-delegation>", "</adk:secretary-delegation>")
            }
            Self::ToolOutputEfficiency => (
                "<adk:tool-output-efficiency>",
                "</adk:tool-output-efficiency>",
            ),
            Self::RuntimeGuide => ("<adk:runtime-guide>", "</adk:runtime-guide>"),
        }
    }

    pub fn frame(self, body: &str) -> String {
        let (open, close) = self.boundary();
        format!("{open}\n{body}\n{close}")
    }

    pub const ALL: [Self; 16] = [
        Self::Base,
        Self::Compression,
        Self::Rules,
        Self::Api,
        Self::Memory,
        Self::Peers,
        Self::ReviewRules,
        Self::ReviewTuning,
        Self::LiteChannelRules,
        Self::SharedAgentRules,
        Self::RoleBinding,
        Self::LongtermMemory,
        Self::SecretaryPolicy,
        Self::SecretaryDelegation,
        Self::ToolOutputEfficiency,
        Self::RuntimeGuide,
    ];
}

/// Remove leading Claude/Codex TUI housekeeping text that can be emitted by
/// resume/meta prompts before the real assistant body. Preserve legitimate
/// prose like "No response requested. But ..." where the phrase is part of
/// the answer rather than a standalone chrome chunk.
pub fn strip_leading_tui_response_chrome(input: &str) -> String {
    let mut stripped = input;
    let mut changed = false;
    loop {
        let trimmed = stripped.trim_start();
        if let Some(prefix) = TUI_IDLE_RESPONSE_CHROME_PREFIXES
            .iter()
            .find(|prefix| leading_tui_chrome_prefix_matches(trimmed, prefix))
        {
            changed = true;
            stripped = &trimmed[prefix.len()..];
            continue;
        }
        return if changed {
            trimmed.to_string()
        } else {
            input.to_string()
        };
    }
}

/// True when `text` is exactly one TUI chrome phrase apart from surrounding whitespace.
pub(crate) fn is_standalone_tui_response_chrome(text: &str) -> bool {
    TUI_IDLE_RESPONSE_CHROME_PREFIXES.contains(&text.trim())
}

fn leading_tui_chrome_prefix_matches(trimmed: &str, prefix: &str) -> bool {
    let Some(rest) = trimmed.strip_prefix(prefix) else {
        return false;
    };
    rest.is_empty()
        || rest.starts_with('\n')
        || rest.starts_with('\r')
        || rest.chars().next().is_some_and(|ch| !ch.is_whitespace())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_tags_require_a_start_boundary() {
        let tag = "task-notification";
        assert!(starts_with_xmlish_tag("<task-notification>", tag));
        assert!(starts_with_xmlish_tag("<task-notification id='1'>", tag));
        assert!(starts_with_xmlish_tag("<task-notification\u{2003}>", tag));
        assert!(!starts_with_xmlish_tag("<task-notification-extra>", tag));
        assert!(!starts_with_xmlish_tag("<task-notification", tag));
        assert!(!starts_with_xmlish_tag("See <task-notification>", tag));
    }
}
