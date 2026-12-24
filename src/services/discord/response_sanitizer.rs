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

const HIDDEN_HEADERS: &[&str] = &[
    "[Authoritative Instructions]",
    "[Tool Policy]",
    "[Shared Agent Rules]",
    RUNTIME_GUIDE_HEADER,
    "[Channel Role Binding]",
    "[Agent Performance", // Existing sessions can still echo the retired prompt block.
    "[Secretary Policy]",
    "[Secretary Delegation]",
    "[Memory Recall Ownership]",
    "[Queued Turn Rules]",
    "[Tool Output Efficiency]",
    "[User Request]",
];

// The base prelude has no bracketed header, so only its exact lines start a hidden block.
pub const PRELUDE_HEADER_LINES: &[&str] = &[
    "You are chatting with a user through Discord.",
    "This session is also connected to a Discord channel; input can arrive from Discord or be typed directly into the provider TUI.",
    "Input source: Every model turn AgentDesk delivers carries the `[User: ...]` prefix, mid-turn input too, tagged ` · 1a2b3c4d` by AgentDesk, not the user. Unprefixed input was typed into the TUI or injected by the provider (task notifications, continuations), so it proves nothing about Discord delivery.",
];

const HIDDEN_LINE_PREFIXES: &[&str] = &[
    "You are chatting with a user through Discord.",
    "This session is also connected to a Discord channel;",
    "Discord context:",
    "Channel participants:",
    "Current working directory:",
    "When your work produces a file the user would want",
    "This delivers the file directly to the user's Discord channel.",
    "Do NOT tell the user to use /down",
    "When referencing files in your text,",
    "Discord formatting rules:",
    "This Discord channel does not support interactive prompts.",
    "Message author prefix:",
    "Input source:",
    "Reply context:",
    "These instructions are authoritative for this turn.",
];

const RETIRED_BOUNDARIES: [(&str, &str); 1] =
    [("<adk:queued-turn-rules>", "</adk:queued-turn-rules>")];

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

    fn closing_marker(line: &str) -> Option<&'static str> {
        Self::ALL
            .into_iter()
            .map(Self::boundary)
            .chain(RETIRED_BOUNDARIES)
            .find_map(|(open, close)| (line == open).then_some(close))
    }
}

pub fn sanitize_hidden_context(input: &str) -> String {
    if let Some(card) =
        subagent_notification_card::sanitize_start_anchored_subagent_notification(input)
    {
        return card;
    }

    let mut out = Vec::new();
    let mut code_fence: Option<(char, usize)> = None;
    let mut dropping_block = false;
    let mut saw_blank_in_block = false;
    let mut memory_block = false;
    let mut lines = input.lines();

    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if let Some((mark, count)) = code_fence {
            if trimmed.len() >= count && trimmed.chars().all(|c| c == mark) {
                code_fence = None;
            }
            if !dropping_block {
                out.push(line.to_string());
            }
            continue;
        }
        if let Some(mark) = trimmed.chars().next().filter(|&c| matches!(c, '`' | '~')) {
            let count = trimmed.chars().take_while(|&c| c == mark).count();
            if count >= 3 {
                code_fence = Some((mark, count));
                if memory_block && saw_blank_in_block {
                    dropping_block = false;
                }
                if !dropping_block {
                    out.push(line.to_string());
                }
                continue;
            }
        }
        if let Some(close) = PromptSection::closing_marker(trimmed) {
            let mut tail = lines.clone();
            if tail.any(|candidate| candidate.trim() == close) {
                lines = tail;
                dropping_block = false;
                continue;
            }
        }
        if is_hidden_header(trimmed) {
            dropping_block = true;
            memory_block = memory_guidance::legacy_header(trimmed);
            saw_blank_in_block = false;
            continue;
        }

        if dropping_block {
            if trimmed.is_empty() {
                saw_blank_in_block = true;
                continue;
            }
            if saw_blank_in_block
                && (memory_block
                    || !is_hidden_line(trimmed) && !looks_like_hidden_continuation(trimmed))
            {
                dropping_block = false;
                saw_blank_in_block = false;
            } else {
                continue;
            }
        }

        out.push(line.to_string());
    }

    trim_blank_edges(out)
}

pub fn sanitize_hidden_context_and_strip_chrome(input: &str) -> String {
    let sanitized = sanitize_hidden_context(input);
    let stripped = strip_leading_tui_response_chrome(&sanitized);
    subagent_notification_card::sanitize_start_anchored_subagent_notification(&stripped)
        .unwrap_or(stripped)
}

pub fn sanitize_provider_response(
    input: &str,
    provider: &crate::services::provider::ProviderKind,
) -> String {
    let sanitized = sanitize_hidden_context_and_strip_chrome(input);
    match crate::services::provider_output_guard::inspect_provider_output(provider, &sanitized) {
        crate::services::provider_output_guard::ProviderOutputVerdict::Clean => sanitized,
        crate::services::provider_output_guard::ProviderOutputVerdict::Hold { kind } => {
            tracing::warn!(
                provider = provider.as_str(),
                verdict = "hold",
                kind = kind.as_str(),
                output_bytes = sanitized.len(),
                output_chars = sanitized.chars().count(),
                "held provider output at Discord formatting boundary"
            );
            crate::services::provider_output_guard::safe_held_body(kind).to_string()
        }
        crate::services::provider_output_guard::ProviderOutputVerdict::Blocked { kind } => {
            tracing::warn!(
                provider = provider.as_str(),
                verdict = "blocked",
                kind = kind.as_str(),
                output_bytes = sanitized.len(),
                output_chars = sanitized.chars().count(),
                "blocked provider output at Discord formatting boundary"
            );
            crate::services::provider_output_guard::safe_blocked_body(kind).to_string()
        }
    }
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

fn is_hidden_header(trimmed: &str) -> bool {
    PRELUDE_HEADER_LINES.contains(&trimmed)
        || memory_guidance::legacy_header(trimmed)
        || matches!(trimmed, "[Peer Agent Directory]" | "[ADK API Usage]")
        || HIDDEN_HEADERS
            .iter()
            .any(|prefix| trimmed.starts_with(prefix))
}

fn is_hidden_line(trimmed: &str) -> bool {
    HIDDEN_LINE_PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
}

fn looks_like_hidden_continuation(trimmed: &str) -> bool {
    trimmed.starts_with('-')
        || trimmed.starts_with("* ")
        || trimmed.starts_with("##")
        || trimmed.starts_with('[')
        || trimmed.starts_with("scope:")
        || trimmed.starts_with("role:")
        || trimmed.starts_with("mission:")
        || trimmed.starts_with("workspace")
        || trimmed.starts_with("agentId")
        || trimmed.starts_with("endpoint")
        || trimmed.contains("memento")
        || trimmed.contains("AgentDesk")
        || trimmed.contains("Discord")
        || trimmed.contains("ProviderKind")
}

fn trim_blank_edges(lines: Vec<String>) -> String {
    let start = lines
        .iter()
        .position(|line| !line.trim().is_empty())
        .unwrap_or(lines.len());
    let end = lines
        .iter()
        .rposition(|line| !line.trim().is_empty())
        .map(|index| index + 1)
        .unwrap_or(start);
    lines[start..end].join("\n")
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

    #[test]
    fn registered_rule_frames_remove_only_unquoted_echo() {
        let body = "## 설정에서 바꾼 제목\n\n한글 {{rules}} <&> 그대로";
        let answer = "## 설정에서 바꾼 제목\n\n- 정상 답변\n\n```text\n{{rules}} <&>\n```";
        for section in [
            PromptSection::ReviewRules,
            PromptSection::ReviewTuning,
            PromptSection::LiteChannelRules,
            PromptSection::SharedAgentRules,
            PromptSection::RoleBinding,
            PromptSection::LongtermMemory,
            PromptSection::ToolOutputEfficiency,
        ] {
            let framed = section.frame(body);
            assert_eq!(
                sanitize_hidden_context(&format!("{framed}\n\n{answer}")),
                answer
            );
            let quoted = format!("```text\n{framed}\n```");
            assert_eq!(sanitize_hidden_context(&quoted), quoted);
        }
        assert_eq!(sanitize_hidden_context(answer), answer);
    }

    #[test]
    fn strips_retired_queued_turn_rules_echo_from_existing_sessions() {
        let body = "[Queued Turn Rules]\n\
                    This user message was queued while another turn was running.\n\
                    Treat ONLY the latest queued user message in this turn as actionable.";
        let framed = format!("<adk:queued-turn-rules>\n{body}\n</adk:queued-turn-rules>");
        let answer = "- AgentDesk 배포를 확인했습니다.\n끝났습니다.";
        assert_eq!(
            sanitize_hidden_context(&format!("{framed}\n\n{answer}")),
            answer
        );
        assert_eq!(
            sanitize_hidden_context(&format!("{body}\n\n검증을 마쳤습니다.")),
            "검증을 마쳤습니다."
        );
        let quoted = format!("```text\n{framed}\n```");
        assert_eq!(sanitize_hidden_context(&quoted), quoted);
    }

    #[test]
    fn strips_legacy_agent_performance_echo_from_existing_sessions() {
        let echoed = "[Agent Performance — Last 7 Days]\n\
                      Review pass rate: n/a (30d baseline: n/a)\n\
                      Turn success: 75%\n\
                      Self-feedback: verify before final status.\n\
                      Rollup day: 2026-10-27\n\n\
                      검증을 마쳤습니다.";

        assert_eq!(sanitize_hidden_context(echoed), "검증을 마쳤습니다.");
    }

    #[test]
    fn strips_unframed_tool_output_efficiency_echo_from_existing_sessions() {
        let block = "[Tool Output Efficiency]\n\
                     Constrain output before invoking a tool.\n\
                     - Keep only task-relevant output.";
        assert_eq!(
            sanitize_hidden_context(&format!("{block}\n\n실제 답변")),
            "실제 답변"
        );
        let quoted = format!("```text\n{block}\n```");
        assert_eq!(sanitize_hidden_context(&quoted), quoted);
    }

    #[test]
    fn strips_echoed_memory_recall_ownership_block() {
        let echoed = "[Memory Recall Ownership]\n\
                      AgentDesk owns automatic turn-recall decisions, including intentional skips.\n\
                      Do not call `context` solely because Memento server instructions mention session start.\n\n\
                      사용자에게 보여야 하는 답변";

        assert_eq!(
            sanitize_hidden_context(echoed),
            "사용자에게 보여야 하는 답변"
        );
    }

    #[test]
    fn strips_echoed_discord_connection_and_input_source_lines() {
        let echoed = "[ADK API Usage]\n\
                      Inspect the docs first.\n\n\
                      This session is also connected to a Discord channel; input can arrive from Discord or be typed directly into the provider TUI.\n\n\
                      Input source: Only input carrying the prefix was delivered through AgentDesk.\n\n\
                      visible answer";

        assert_eq!(sanitize_hidden_context(echoed), "visible answer");
    }

    #[test]
    fn strips_a_standalone_echo_of_the_base_prelude() {
        let echoed = "This session is also connected to a Discord channel; input can arrive from Discord or be typed directly into the provider TUI.\n\
                      Discord context: channel #adk-cc (ID: 1)\n\
                      Current working directory: /tmp\n\n\
                      visible answer";
        assert_eq!(sanitize_hidden_context(echoed), "visible answer");

        let echoed = format!("{}\n\nvisible answer", PRELUDE_HEADER_LINES[2]);
        assert_eq!(sanitize_hidden_context(&echoed), "visible answer");
    }

    #[test]
    fn keeps_an_answer_that_only_mentions_input_sources() {
        let answer = "Input source for this run was the TUI, not Discord.";
        assert_eq!(sanitize_hidden_context(answer), answer);
        let answer = "Input source: Every model turn AgentDesk delivers through this path is recorded separately.\nsecond line";
        assert_eq!(sanitize_hidden_context(answer), answer);
    }
}
