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

    pub fn split_prefix(self, text: &str) -> Option<(&str, &str)> {
        let (open, close) = self.boundary();
        let (_, rest) = text.strip_prefix(open)?.split_once(close)?;
        Some(text.split_at(text.len() - rest.len()))
    }

    pub const ALL: [Self; 15] = [
        Self::Base,
        Self::Compression,
        Self::Rules,
        Self::Api,
        Self::Memory,
        Self::Peers,
        Self::ReviewRules,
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

pub fn strip_leading_tui_response_chrome(input: &str) -> String {
    let mut text = input;
    while let Some(rest) = TUI_IDLE_RESPONSE_CHROME_PREFIXES
        .iter()
        .find_map(|prefix| text.trim_start().strip_prefix(prefix))
    {
        if rest.starts_with(char::is_whitespace) && !rest.starts_with(['\n', '\r']) {
            break;
        }
        text = rest.trim_start();
    }
    text.to_owned()
}

pub(crate) fn is_standalone_tui_response_chrome(text: &str) -> bool {
    TUI_IDLE_RESPONSE_CHROME_PREFIXES.contains(&text.trim())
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
