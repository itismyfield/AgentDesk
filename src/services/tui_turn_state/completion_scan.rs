use super::*;
use crate::services::agent_protocol::claude_record::LocalCommand;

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
    }
    #[test]
    fn structured_jsonl_scan_tracks_the_last_turn() {
        use StrictTerminatorScan::{Busy, Idle};

        let duration = r#"{"type":"system","subtype":"turn_duration","session_id":"s"}"#;
        let user = r#"{"type":"user","message":{"content":"hi"}}"#;
        let done = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"done"}]}}"#;
        let result = r#"{"type":"result","result":"done","session_id":"s"}"#;
        let working =
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"working"}]}}"#;
        let fragment = r#"{"ty"#;
        let torn_permission = r#"{"type":"permission-mode","mode":"def"#;
        let model_mode = r#"{"type":"model-mode","model":"opus"}"#;
        let assistant =
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"x"}]}}"#;

        let cases: &[(&str, &[&str], StrictTerminatorScan)] = &[
            ("idle terminator", &[duration], Idle),
            (
                "trailing housekeeping",
                &[
                    user,
                    done,
                    r#"{"type":"system","subtype":"stop_hook_summary","session_id":"s"}"#,
                    duration,
                    r#"{"type":"last-prompt","prompt":"hi"}"#,
                    r#"{"type":"ai-title","title":"chat"}"#,
                    r#"{"type":"mode","mode":"default"}"#,
                    r#"{"type":"permission-mode","mode":"default"}"#,
                    r#"{"type":"pr-link","url":"https://example.com/pr/1"}"#,
                ],
                Idle,
            ),
            (
                "inflight user",
                &[
                    result,
                    r#"{"type":"user","message":{"content":"next question"}}"#,
                    r#"{"type":"attachment","path":"/tmp/x"}"#,
                ],
                Busy,
            ),
            ("streaming", &[user, working], Busy),
            ("quick exit", &[user, done, result], Idle),
            ("partial new user", &[result, fragment], Busy),
            (
                "torn housekeeping",
                &[user, done, result, torn_permission],
                Idle,
            ),
            ("unidentifiable fragment", &[result, fragment], Busy),
            (
                "torn active user",
                &[result, r#"{"type":"user","message":{"content":"new prompt"#],
                Busy,
            ),
            (
                "interior corruption",
                &[result, r#"{interior-corruption"#, torn_permission],
                Busy,
            ),
            (
                "torn mode above streaming",
                &[user, working, r#"{"type":"mode","mode":"def"#],
                Busy,
            ),
            (
                "renamed mode after terminator",
                &[
                    result,
                    model_mode,
                    r#"{"type":"permission_mode","permissionMode":"default"}"#,
                ],
                Idle,
            ),
            (
                "renamed mode without terminator",
                &[user, assistant, model_mode],
                Busy,
            ),
            (
                "unknown above streaming",
                &[
                    user,
                    assistant,
                    r#"{"type":"some-brand-new-envelope","data":1}"#,
                ],
                Busy,
            ),
        ];
        for (case, lines, expected) in cases {
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), lines.join("\n")).unwrap();
            let window = read_recent_jsonl_window(file.path(), TURN_STATE_TAIL_BYTES).unwrap();
            assert!(window.window_covers_file);
            assert_eq!(
                scan_strict_terminator(&ProviderKind::Claude, &window),
                *expected,
                "{case}"
            );
        }
    }
}
