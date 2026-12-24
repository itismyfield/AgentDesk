//! Provider-aware guard for assistant prose crossing an AgentDesk boundary.
//!
//! Claude harness control data is never redacted in place. The whole response
//! or streaming frame is classified so callers can pass it unchanged, hold it
//! without advancing delivery state, or replace it with a static safe body.

use pulldown_cmark::{Event, Options, Parser, Tag};

use crate::services::provider::ProviderKind;

const SYSTEM_BANNER: &str = "[SYSTEM NOTIFICATION - NOT USER INPUT]";
const PRIVATE_TASK_ANCHORS: &[&str] = &[
    "<task-notification>",
    "<task-id>",
    "<tool-use-id>",
    "<output-file>",
];
const CONTROL_ANCHORS: &[&str] = &[
    SYSTEM_BANNER,
    "<task-notification>",
    "<task-id>",
    "<tool-use-id>",
    "<output-file>",
    "<invoke name=",
    "<parameter",
    "</parameter>",
    "</invoke>",
];

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum ProviderOutputKind {
        ClaudeSystemNotification => "claude_system_notification",
        ClaudeToolWrapper => "claude_tool_wrapper",
        PartialControlMarker => "partial_control_marker",
    }
    pub fn as_str(self) -> &'static str
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderOutputVerdict {
    Clean,
    Hold { kind: ProviderOutputKind },
    Blocked { kind: ProviderOutputKind },
}

pub fn inspect_provider_output(provider: &ProviderKind, text: &str) -> ProviderOutputVerdict {
    if !matches!(provider, ProviderKind::Claude) {
        return ProviderOutputVerdict::Clean;
    }
    inspect_claude_prose(&markdown_prose(text))
}

fn inspect_claude_prose(prose: &str) -> ProviderOutputVerdict {
    if prose.contains(SYSTEM_BANNER)
        && PRIVATE_TASK_ANCHORS
            .iter()
            .any(|anchor| prose.contains(anchor))
    {
        return ProviderOutputVerdict::Blocked {
            kind: ProviderOutputKind::ClaudeSystemNotification,
        };
    }
    if tool_wrapper_compound_present(prose) {
        return ProviderOutputVerdict::Blocked {
            kind: ProviderOutputKind::ClaudeToolWrapper,
        };
    }
    if trailing_control_prefix(prose) {
        return ProviderOutputVerdict::Hold {
            kind: ProviderOutputKind::PartialControlMarker,
        };
    }
    ProviderOutputVerdict::Clean
}

fn tool_wrapper_compound_present(prose: &str) -> bool {
    (prose.contains("<invoke name=") && contains_parameter_token(prose))
        || tokens_separated_only_by_whitespace(prose, "</parameter>", "</invoke>")
}

fn contains_parameter_token(prose: &str) -> bool {
    prose.contains("</parameter>")
        || prose.match_indices("<parameter").any(|(index, token)| {
            prose[index + token.len()..]
                .chars()
                .next()
                .is_some_and(|next| next.is_whitespace() || matches!(next, '>' | '='))
        })
}

fn tokens_separated_only_by_whitespace(text: &str, first: &str, second: &str) -> bool {
    let mut remaining = text;
    while let Some(index) = remaining.find(first) {
        let after = &remaining[index + first.len()..];
        if after.trim_start().starts_with(second) {
            return true;
        }
        remaining = after;
    }
    false
}

fn trailing_control_prefix(prose: &str) -> bool {
    CONTROL_ANCHORS.iter().any(|anchor| {
        let max_len = prose.len().min(anchor.len().saturating_sub(1));
        (1..=max_len)
            .rev()
            .any(|len| prose.ends_with(&anchor[..len]))
    })
}

fn markdown_prose(text: &str) -> String {
    let mut prose = String::with_capacity(text.len());
    let mut code_block_depth = 0usize;
    for event in Parser::new_ext(text, Options::empty()) {
        match event {
            Event::Start(Tag::CodeBlock(_)) => code_block_depth += 1,
            Event::End(Tag::CodeBlock(_)) => code_block_depth = code_block_depth.saturating_sub(1),
            Event::Code(_) => {}
            Event::Text(value) | Event::Html(value) if code_block_depth == 0 => {
                prose.push_str(&value);
            }
            Event::SoftBreak | Event::HardBreak if code_block_depth == 0 => prose.push('\n'),
            _ => {}
        }
    }
    prose
}
