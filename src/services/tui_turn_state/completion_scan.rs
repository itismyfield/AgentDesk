use super::*;
use crate::services::agent_protocol::claude_record::LocalCommand;

pub(super) fn claude_classifier_stopped(window: &JsonlTailWindow) -> Option<bool> {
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
                    && partial_is_skippable_housekeeping(trimmed)
                {
                    allow_torn_trailing_skip = false;
                    continue;
                }
                return Some(false);
            }
        };
        allow_torn_trailing_skip = false;
        let row = ClaudeRecord::new(&json);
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
            Some(true) => return Some(true),
            None => return window.window_covers_file.then_some(false),
            Some(false) => {}
        }
        match row.turn_state() {
            Some(TuiTurnState::Idle) => return Some(skipped_local),
            Some(TuiTurnState::Streaming | TuiTurnState::UserSubmitted) => return Some(false),
            Some(TuiTurnState::Unknown) | None => continue,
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

fn partial_is_skippable_housekeeping(trimmed: &str) -> bool {
    if !trimmed.trim_start().starts_with('{') {
        return false;
    }
    let Some(type_value) = top_level_string_field_fragment(trimmed, "type") else {
        return false;
    };
    is_interactive_mode_housekeeping_type(&type_value)
}

pub(super) fn is_interactive_mode_housekeeping_type(type_str: &str) -> bool {
    type_str == "mode"
        || type_str.ends_with("-mode")
        || type_str.ends_with("_mode")
        || type_str.contains("permission")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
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

        window.lines = vec![output.into()];
        assert_eq!(claude_classifier_stopped(&window), None);
        window.window_covers_file = true;
        assert_eq!(claude_classifier_stopped(&window), Some(true));

        let torn_permission = r#"{"type":"permission-mode","mode":"def"#;
        window.lines = vec![
            r#"{"type":"result"}"#.into(),
            prompt.into(),
            output.into(),
            torn_permission.into(),
        ];
        assert_eq!(claude_classifier_stopped(&window), Some(true));
        *window.lines.last_mut().unwrap() = r#"{"type":"user","message":"new"#.into();
        assert_eq!(claude_classifier_stopped(&window), Some(false));
        *window.lines.last_mut().unwrap() = torn_permission.into();
        window.lines.insert(3, "{interior-corruption".into());
        assert_eq!(claude_classifier_stopped(&window), Some(false));

        let refusal = r#"{"type":"system","subtype":"model_refusal_no_fallback","refusedUserMessageUuid":"u","sessionId":"s"}"#;
        window.lines = vec![refusal.into()];
        assert_eq!(claude_classifier_stopped(&window), Some(false));
        window.window_covers_file = false;
        assert_eq!(claude_classifier_stopped(&window), None);
        let prompt = r#"{"type":"user","uuid":"u","sessionId":"s","message":{"content":"real"}}"#;
        window.lines.insert(0, prompt.into());
        assert_eq!(claude_classifier_stopped(&window), Some(true));
        window.lines[0] = prompt.replace(r#""sessionId":"s""#, r#""sessionId":"other""#);
        assert_eq!(claude_classifier_stopped(&window), Some(false));
    }
}
