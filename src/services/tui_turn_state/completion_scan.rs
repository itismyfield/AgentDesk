use super::*;
use crate::services::agent_protocol::claude_record::LocalCommand;

pub(super) fn claude_classifier_stopped(window: &JsonlTailWindow) -> Option<bool> {
    let lines = &window.lines;
    let mut local_output = None;
    let mut skipped_local = false;
    for (rev_index, line) in lines.iter().rev().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(json) = serde_json::from_str::<Value>(trimmed) else {
            if rev_index == 0
                && is_torn_trailing_fragment(trimmed)
                && top_level_string_field_fragment(trimmed, "type")
                    .is_some_and(|kind| is_interactive_mode_housekeeping_type(&kind))
            {
                continue;
            }
            return Some(false);
        };
        let row = ClaudeRecord::new(&json);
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
        match claude_classifier_ends_turn(row, &lines[..lines.len() - rev_index - 1]) {
            Some(true) => return Some(true),
            None => return window.window_covers_file.then_some(false),
            Some(false) => {}
        }
        match row.turn_state() {
            Some(TuiTurnState::Idle) => return Some(skipped_local),
            Some(TuiTurnState::Streaming | TuiTurnState::UserSubmitted) => return Some(false),
            Some(TuiTurnState::Unknown) | None => {}
        }
    }
    if skipped_local || local_output.is_some() {
        return window.window_covers_file.then_some(true);
    }
    Some(false)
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
