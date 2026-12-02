use crate::services::terminal_status_formatting::{
    ContextWindowUsage, format_usage_status_segments,
};
use crate::services::tui_turn_state::TuiTurnState;

pub(crate) fn render_prompt_readiness_panel_line(
    model_label: &str,
    progress_bar: &str,
    usage: Option<String>,
) -> Option<String> {
    usage.map(|usage| format!("  {model_label} │ {progress_bar} │ {usage}"))
}

fn normalize_prompt_readiness_panel_line(line: &str) -> Option<String> {
    let raw_segments = line.trim().split(" │ ").collect::<Vec<_>>();
    let segments = raw_segments
        .iter()
        .map(|segment| segment.trim())
        .collect::<Vec<_>>();
    let model_label = *segments.first()?;
    let model_name = model_label.strip_prefix("🤖 ")?;
    if model_name.is_empty() {
        return None;
    }
    let progress_bar = *segments.get(1)?;
    if progress_bar.is_empty()
        || !progress_bar
            .chars()
            .all(|character| matches!(character, '█' | '░'))
    {
        return None;
    }
    let context_percent = segments.get(2)?.strip_suffix('%')?.parse::<u64>().ok()?;
    let tokens = *raw_segments.get(3)?;
    let (used_lexeme, window_lexeme) = tokens.split_once('/')?;
    let context = ContextWindowUsage {
        used_tokens: parse_compact_tokens(used_lexeme)?,
        window_tokens: parse_compact_tokens(window_lexeme)?,
    };
    if context.window_tokens == 0 {
        return None;
    }
    let rendered_percent = ((u128::from(context.used_tokens.min(context.window_tokens)) * 100)
        / u128::from(context.window_tokens)) as u64;
    if rendered_percent != context_percent
        || !segments.iter().skip(4).all(|segment| {
            ["5h:", "7d:", "7d-F:"]
                .iter()
                .any(|prefix| segment.starts_with(prefix))
        })
    {
        return None;
    }

    let context_usage = format!("ctw: {context_percent}% ({used_lexeme}/{window_lexeme})");
    let usage = format_usage_status_segments(segments.iter().skip(4).copied(), None)
        .map(|quota_usage| format!("{quota_usage} │ {context_usage}"))
        .unwrap_or(context_usage);
    render_prompt_readiness_panel_line(model_label, progress_bar, Some(usage))
}

fn parse_compact_tokens(value: &str) -> Option<u64> {
    const U64_UPPER_EXCLUSIVE: f64 = 18_446_744_073_709_551_616.0;

    let (number, multiplier) = if let Some(value) = value.strip_suffix('K') {
        (value, 1_000.0)
    } else if let Some(value) = value.strip_suffix('M') {
        (value, 1_000_000.0)
    } else {
        if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        return value.parse().ok();
    };
    let (integer, fraction) = number
        .split_once('.')
        .map_or((number, None), |(integer, fraction)| {
            (integer, Some(fraction))
        });
    if integer.is_empty()
        || !integer.bytes().all(|byte| byte.is_ascii_digit())
        || fraction.is_some_and(|fraction| {
            fraction.is_empty() || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        })
    {
        return None;
    }
    let number = number.parse::<f64>().ok()?;
    let scaled = number * multiplier;
    (number.is_finite() && scaled.is_finite() && scaled < U64_UPPER_EXCLUSIVE)
        .then_some(scaled as u64)
}

pub(crate) fn normalize_prompt_readiness_panel_in_capture(pane: &str) -> String {
    pane.lines()
        .map(|line| normalize_prompt_readiness_panel_line(line).unwrap_or_else(|| line.to_string()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Return line indexes occupied by authenticated Claude TUI background-agent
/// chrome. The three shapes deliberately include their TUI-only placement:
/// a spinner footer, an indented management affordance, or a contiguous task
/// table headed by `⏺ main`. Text in an assistant response may use the same
/// words or `◯` bullet, but it cannot satisfy these structural anchors.
pub(crate) fn claude_tui_background_agent_status_line_indexes(pane: &str) -> Vec<usize> {
    let lines = pane.lines().collect::<Vec<_>>();
    let Some(prompt_index) = lines
        .iter()
        .rposition(|line| line.trim_start().starts_with('❯'))
    else {
        return Vec::new();
    };
    // Claude's persistent chrome is painted around the active bottom composer.
    // A waiting footer has its own separator/composer block; a management
    // affordance directly precedes the composer; and a task table is below it.
    // Require these adjacent structures so transcript text quoting exact chrome
    // cannot become a keep-alive signal.
    let mut statuses = Vec::new();
    if let Some(footer_index) =
        claude_tui_background_agent_footer_before_composer(&lines, prompt_index)
    {
        statuses.push(footer_index);
    }
    if prompt_index >= 2
        && is_claude_tui_background_agent_management_header(lines[prompt_index - 2])
        && is_claude_tui_background_agent_management_line(lines[prompt_index - 1])
    {
        statuses.push(prompt_index - 1);
    }

    let mut task_table_open = false;
    for (index, line) in lines.iter().enumerate().skip(prompt_index + 1) {
        if line.starts_with("  ⏺ main") {
            task_table_open = true;
            continue;
        }
        if task_table_open {
            if is_claude_tui_background_agent_task_row(line) {
                statuses.push(index);
                continue;
            }
            break;
        }
    }

    statuses
}

fn claude_tui_background_agent_footer_before_composer(
    lines: &[&str],
    prompt_index: usize,
) -> Option<usize> {
    let separator_index = prompt_index.checked_sub(1)?;
    if !is_claude_tui_horizontal_separator(lines[separator_index]) {
        return None;
    }
    const MAX_FOOTER_BLANK_LINES: usize = 1;
    let blank_lines = lines[..separator_index]
        .iter()
        .rev()
        .take_while(|line| line.trim().is_empty())
        .count();
    if blank_lines > MAX_FOOTER_BLANK_LINES {
        return None;
    }
    let footer_index = separator_index.checked_sub(blank_lines + 1)?;
    is_claude_tui_background_agent_footer(lines[footer_index]).then_some(footer_index)
}

fn is_claude_tui_horizontal_separator(line: &str) -> bool {
    line.chars().count() >= 8 && line.chars().all(|character| character == '─')
}

fn is_claude_tui_background_agent_footer(line: &str) -> bool {
    let Some(count) = line.strip_prefix("✻ Waiting for ") else {
        return false;
    };
    let count = count
        .strip_suffix(" background agent to finish")
        .or_else(|| count.strip_suffix(" background agents to finish"));
    count.is_some_and(|count| !count.is_empty() && count.bytes().all(|byte| byte.is_ascii_digit()))
}

fn is_claude_tui_background_agent_management_header(line: &str) -> bool {
    line.starts_with("⏺ Agent(") && line.ends_with(')')
}

fn is_claude_tui_background_agent_management_line(line: &str) -> bool {
    let Some(affordance) = line.strip_prefix("  ⎿  Backgrounded agent (") else {
        return false;
    };
    affordance.ends_with(')') && affordance.contains("↓ to manage · ctrl+o to expand")
}

fn is_claude_tui_background_agent_task_row(line: &str) -> bool {
    line.strip_prefix("  ◯ ").is_some_and(|row| {
        row.split_whitespace().any(|value| {
            let Some(unit) = value.chars().last() else {
                return false;
            };
            matches!(unit, 's' | 'm' | 'h')
                && value.strip_suffix(unit).is_some_and(|digits| {
                    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
                })
        })
    })
}

/// Return foreground live-turn evidence from a Claude TUI pane.
///
/// A completed foreground turn may leave detached background-agent chrome on
/// screen. That chrome is ignored only when the session-bound transcript has
/// authoritatively reached `Idle`; busy or unknown transcripts keep the full,
/// conservative pane classifier.
pub(super) fn pane_has_foreground_busy_evidence(
    pane: &str,
    capture_available: bool,
    transcript_turn_state: Option<TuiTurnState>,
) -> bool {
    if !capture_available {
        return false;
    }
    if transcript_turn_state != Some(TuiTurnState::Idle) {
        return crate::services::tmux_common::tmux_capture_indicates_claude_tui_busy(pane);
    }

    let background_status_lines = claude_tui_background_agent_status_line_indexes(pane);
    let foreground_only = pane
        .lines()
        .enumerate()
        .filter_map(|(index, line)| (!background_status_lines.contains(&index)).then_some(line))
        .collect::<Vec<_>>()
        .join("\n");
    crate::services::tmux_common::tmux_capture_indicates_claude_tui_busy(&foreground_only)
}

/// Derive the timeout diagnostic from the transcript when it is conclusive.
/// Unknown/no transcript retains the legacy pane-marker fallback.
pub(super) fn previous_turn_still_running(
    pane_alive: bool,
    prompt_marker_detected: bool,
    transcript_turn_state: Option<TuiTurnState>,
) -> bool {
    pane_alive
        && match transcript_turn_state {
            Some(TuiTurnState::Idle) => false,
            Some(TuiTurnState::Streaming | TuiTurnState::UserSubmitted) => true,
            Some(TuiTurnState::Unknown) | None => !prompt_marker_detected,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BACKGROUND_WAITING_PANE: &str = "\
⏺ Foreground answer complete
✻ Waiting for 3 background agents to finish
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  ◆ Opus(M) │ Tools: 224 done
  ⏵⏵ bypass permissions on · 2 shells

  ⏺ main
  ◯ reviewer       Watching CI                         6m 13s
  ◯ implementer    Updating tests                      3m 52s";

    #[test]
    fn production_capture_normalizes_context_panel_through_shared_formatter_4822() {
        let pane = "answer\n────────────────\n❯\n────────────────\n  🤖 Opus(H) │ ███░░░░░░░ │ 26% │ 265K/1.0M │ 5h: 8% (3h0m) │ 7d: 55% (1d23h)";
        let normalized = normalize_prompt_readiness_panel_in_capture(pane);

        assert_eq!(
            normalized,
            "answer\n────────────────\n❯\n────────────────\n  🤖 Opus(H) │ ███░░░░░░░ │ 5h: 8% (3h0m) │ 7d: 55% (1d23h) │ ctw: 26% (265K/1.0M)"
        );
    }

    #[test]
    fn authoritative_idle_excludes_background_agent_status_from_busy_evidence() {
        assert!(!pane_has_foreground_busy_evidence(
            BACKGROUND_WAITING_PANE,
            true,
            Some(TuiTurnState::Idle),
        ));
    }

}
