use super::*;
use crate::services::agent_protocol::claude_record::LocalCommand;

const TURN_STATE_MAX_TAIL_BYTES: u64 = 1024 * 1024;

pub fn jsonl_strict_terminator_idle(provider: &ProviderKind, path: &Path) -> bool {
    let Ok(window) = read_recent_jsonl_window(path, TURN_STATE_TAIL_BYTES) else {
        return false;
    };
    match scan_strict_terminator(provider, &window) {
        StrictTerminatorScan::Idle | StrictTerminatorScan::ClassifierStopped => return true,
        StrictTerminatorScan::Busy => return false,
        StrictTerminatorScan::Inconclusive | StrictTerminatorScan::ClassifierNeedsPrompt => {
            if window.window_covers_file {
                return false;
            }
        }
    }

    let Ok(wide) = read_recent_jsonl_window(path, TURN_STATE_MAX_TAIL_BYTES) else {
        return false;
    };
    match scan_strict_terminator(provider, &wide) {
        StrictTerminatorScan::Idle | StrictTerminatorScan::ClassifierStopped => true,
        StrictTerminatorScan::Busy
        | StrictTerminatorScan::Inconclusive
        | StrictTerminatorScan::ClassifierNeedsPrompt => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StrictTerminatorScan {
    Idle,
    ClassifierStopped,
    ClassifierNeedsPrompt,
    Busy,
    Inconclusive,
}

fn scan_strict_terminator(
    provider: &ProviderKind,
    window: &JsonlTailWindow,
) -> StrictTerminatorScan {
    let lines = &window.lines;
    let mut local_output = None;
    let mut skipped_local = false;
    let mut allow_torn_trailing_skip = true;
    for (rev_index, line) in lines.iter().rev().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let json = match serde_json::from_str::<Value>(trimmed) {
            Ok(json) => json,
            Err(_) => {
                if allow_torn_trailing_skip
                    && rev_index == 0
                    && is_torn_trailing_fragment(trimmed)
                    && partial_is_skippable_housekeeping(provider, trimmed)
                {
                    allow_torn_trailing_skip = false;
                    continue;
                }
                return StrictTerminatorScan::Busy;
            }
        };
        allow_torn_trailing_skip = false;
        let claude = (*provider == ProviderKind::Claude).then(|| ClaudeRecord::new(&json));
        if let Some(row) = claude {
            let earlier = &lines[..lines.len() - rev_index - 1];
            if !row.sidechain {
                if let Some(output) = local_output.take() {
                    let mut command = LocalCommand::default();
                    command.observe(&json, false);
                    if command.observe(&output, false) {
                        skipped_local = true;
                        continue;
                    }
                }
                if LocalCommand::output(&json) {
                    local_output = Some(json);
                    continue;
                }
            }
            match claude_classifier_ends_turn(row, earlier) {
                Some(true) => return StrictTerminatorScan::ClassifierStopped,
                None => return StrictTerminatorScan::ClassifierNeedsPrompt,
                Some(false) => {}
            }
        }
        let classified = match provider {
            ProviderKind::Claude => claude.and_then(ClaudeRecord::turn_state),
            ProviderKind::Codex => codex_envelope_turn_state(&json),
            _ => None,
        };
        match classified {
            Some(TuiTurnState::Idle) if skipped_local => {
                return StrictTerminatorScan::ClassifierStopped;
            }
            Some(TuiTurnState::Idle) => return StrictTerminatorScan::Idle,
            Some(TuiTurnState::Streaming | TuiTurnState::UserSubmitted) => {
                return StrictTerminatorScan::Busy;
            }
            Some(TuiTurnState::Unknown) | None => continue,
        }
    }
    if skipped_local || local_output.is_some() {
        return if window.window_covers_file {
            StrictTerminatorScan::ClassifierStopped
        } else {
            StrictTerminatorScan::ClassifierNeedsPrompt
        };
    }
    StrictTerminatorScan::Inconclusive
}

pub(super) fn claude_classifier_stopped(window: &JsonlTailWindow) -> Option<bool> {
    match scan_strict_terminator(&ProviderKind::Claude, window) {
        StrictTerminatorScan::ClassifierStopped => Some(true),
        StrictTerminatorScan::ClassifierNeedsPrompt if !window.window_covers_file => None,
        _ => Some(false),
    }
}

fn claude_classifier_ends_turn(row: ClaudeRecord<'_>, earlier: &[String]) -> Option<bool> {
    if !row.refusal() {
        return Some(false);
    }
    for line in earlier.iter().rev().filter(|line| !line.trim().is_empty()) {
        let Ok(prior) = serde_json::from_str::<Value>(line) else {
            return Some(false);
        };
        let prior = ClaudeRecord::new(&prior);
        if prior.sidechain {
            continue;
        }
        if prior.turn_end() || (row.api_refusal() && prior.refusal()) {
            return Some(false);
        }
        if let Some(prompt) = prior.prompt_id() {
            return Some(row.refuses(prompt, prior.session_id()));
        }
    }
    None
}

pub fn envelope_is_turn_end_terminator(provider: &ProviderKind, json: &Value) -> bool {
    match provider {
        ProviderKind::Claude => ClaudeRecord::new(json).turn_end(),
        ProviderKind::Codex => json["type"] == "turn.completed",
        _ => false,
    }
}

pub(super) fn is_torn_trailing_fragment(trimmed: &str) -> bool {
    let bytes = trimmed.as_bytes();
    bytes.first() == Some(&b'{') && bytes.last() != Some(&b'}')
}

fn partial_is_skippable_housekeeping(provider: &ProviderKind, trimmed: &str) -> bool {
    if !trimmed.trim_start().starts_with('{') {
        return false;
    }
    let Some(type_value) = top_level_string_field_fragment(trimmed, "type") else {
        return false;
    };
    match provider {
        ProviderKind::Claude => is_interactive_mode_housekeeping_type(&type_value),
        _ => false,
    }
}

pub(super) fn is_interactive_mode_housekeeping_type(type_str: &str) -> bool {
    type_str == "mode"
        || type_str.ends_with("-mode")
        || type_str.ends_with("_mode")
        || type_str.contains("permission")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn local_pair_walks_past_sidechain_and_requires_the_prior_boundary() {
        let pair = include_str!("../../../tests/fixtures/claude_letter_local_command.jsonl");
        let (prompt, output) = pair.split_once('\n').unwrap();
        let mut window = JsonlTailWindow {
            lines: vec![
                prompt.into(),
                r#"{"type":"assistant","isSidechain":true}"#.into(),
                output.into(),
            ],
            window_covers_file: false,
        };
        assert_eq!(claude_classifier_stopped(&window), None);
        window.lines.insert(0, r#"{"type":"result"}"#.into());
        assert_eq!(claude_classifier_stopped(&window), Some(true));
        window.lines[0] = r#"{"type":"user","message":{"content":"real"}}"#.into();
        assert_eq!(claude_classifier_stopped(&window), Some(false));
    }
}
