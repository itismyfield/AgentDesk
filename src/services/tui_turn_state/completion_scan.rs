use super::*;
use crate::services::agent_protocol::claude_record::LocalCommand;

/// Widened re-scan ceiling for when the default 64KB tail lacks a terminator
/// (#3030); bounds the one-time widen so hot call sites never read a multi-MB file.
const TURN_STATE_MAX_TAIL_BYTES: u64 = 1024 * 1024;

/// Strict, relay-offset-independent "is the last turn fully over?" probe used
/// by `jsonl_ready_for_input`'s `offset_behind` path — without it, a written
/// terminator followed by trailing housekeeping reads as Busy forever
/// (#2790, #3030); see [`scan_strict_terminator`] for the walk-back.
pub fn jsonl_strict_terminator_idle(provider: &ProviderKind, path: &Path) -> bool {
    scan_strict_terminator_idle_with_strictness(
        provider,
        path,
        TerminatorStrictness::DrainReadiness,
    )
}

#[cfg(unix)]
pub fn jsonl_relay_inactive(
    provider: &ProviderKind,
    path: &Path,
    identity: (u64, u64),
    minimum_age: std::time::Duration,
    covered: impl FnOnce(u64) -> bool,
) -> bool {
    use std::os::unix::fs::MetadataExt;

    let observed = || {
        let meta = std::fs::symlink_metadata(path).ok()?;
        (meta.is_file() && (meta.dev(), meta.ino()) == identity)
            .then_some((meta.modified().ok()?, meta.len()))
    };
    observed().is_some_and(|(modified, eof)| {
        modified.elapsed().is_ok_and(|age| age >= minimum_age)
            && covered(eof)
            && (eof == 0
                || scan_strict_terminator_idle_with_strictness(
                    provider,
                    path,
                    TerminatorStrictness::RelayInactivity,
                ))
            && observed() == Some((modified, eof))
    })
}

/// Shared windowed reverse-scan driver for the lenient and turn-END-only
/// probes.
fn scan_strict_terminator_idle_with_strictness(
    provider: &ProviderKind,
    path: &Path,
    strictness: TerminatorStrictness,
) -> bool {
    let Ok(window) = read_recent_jsonl_window(path, TURN_STATE_TAIL_BYTES) else {
        // A read error cannot prove the turn has ended → conservative Busy.
        return false;
    };
    match scan_strict_terminator(provider, &window, strictness) {
        StrictTerminatorScan::Idle | StrictTerminatorScan::ClassifierStopped => return true,
        StrictTerminatorScan::Busy => return false,
        // Inconclusive over the whole file stays Busy; otherwise widen once (#3030).
        StrictTerminatorScan::Inconclusive | StrictTerminatorScan::ClassifierNeedsPrompt => {
            if window.window_covers_file {
                return false;
            }
        }
    }

    let Ok(wide) = read_recent_jsonl_window(path, TURN_STATE_MAX_TAIL_BYTES) else {
        return false;
    };
    match scan_strict_terminator(provider, &wide, strictness) {
        StrictTerminatorScan::Idle | StrictTerminatorScan::ClassifierStopped => true,
        // Still no terminator at the 1MB ceiling: stay Busy, not idle-by-default.
        StrictTerminatorScan::Busy
        | StrictTerminatorScan::Inconclusive
        | StrictTerminatorScan::ClassifierNeedsPrompt => false,
    }
}

/// How permissive the reverse scan is about what counts as an Idle verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminatorStrictness {
    RelayInactivity,
    /// Whole "Idle-class" family proves at-rest. Used by [`jsonl_strict_terminator_idle`].
    DrainReadiness,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StrictTerminatorScan {
    /// A definitive terminator proves the turn is over → Ready.
    Idle,
    ClassifierStopped,
    ClassifierNeedsPrompt,
    /// A definitive in-flight signal proves the turn is not over → Busy.
    Busy,
    /// Only housekeeping/unknown envelopes; caller decides whether to widen or stay Busy.
    Inconclusive,
}

/// Reverse-scan for the most recent definitive turn-state envelope. Never
/// reports `Idle` on plausible in-flight evidence — false-idle is worse (#3030).
fn scan_strict_terminator(
    provider: &ProviderKind,
    window: &JsonlTailWindow,
    strictness: TerminatorStrictness,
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
                // A torn trailing write shouldn't pin Busy forever: skip at most
                // ONE such line, only when it's the last non-empty line, looks
                // truncated, and its `type` is a *known* housekeeping marker —
                // not positively proven housekeeping stays Busy (#3030).
                if allow_torn_trailing_skip
                    && rev_index == 0
                    && is_torn_trailing_fragment(trimmed)
                    && partial_is_skippable_housekeeping(provider, trimmed)
                {
                    allow_torn_trailing_skip = false;
                    continue;
                }
                // Any other partial or a second unparseable line can't prove the turn ended.
                return StrictTerminatorScan::Busy;
            }
        };
        // A complete line consumes the budget: a later unparseable line is genuine corruption.
        allow_torn_trailing_skip = false;
        let claude = (*provider == ProviderKind::Claude).then(|| ClaudeRecord::new(&json));
        if let Some(row) = claude {
            let earlier = &lines[..lines.len() - rev_index - 1];
            if strictness == TerminatorStrictness::DrainReadiness && !row.sidechain {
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
            Some(TuiTurnState::Idle) => match strictness {
                // Lenient: any Idle-class envelope proves at-rest.
                TerminatorStrictness::DrainReadiness if skipped_local => {
                    return StrictTerminatorScan::ClassifierStopped;
                }
                TerminatorStrictness::DrainReadiness => return StrictTerminatorScan::Idle,
                TerminatorStrictness::RelayInactivity if *provider == ProviderKind::Codex => {
                    return match json["type"].as_str() {
                        Some("turn.completed" | "event_msg") => StrictTerminatorScan::Idle,
                        _ => StrictTerminatorScan::Busy,
                    };
                }
                TerminatorStrictness::RelayInactivity => {
                    if claude.map_or_else(
                        || envelope_is_turn_end_terminator(provider, &json),
                        ClaudeRecord::turn_end,
                    ) {
                        return StrictTerminatorScan::Idle;
                    }
                    continue;
                }
            },
            Some(TuiTurnState::Streaming | TuiTurnState::UserSubmitted) => {
                return StrictTerminatorScan::Busy;
            }
            None if strictness == TerminatorStrictness::RelayInactivity
                && *provider == ProviderKind::Codex
                && matches!(json["type"].as_str(), Some("turn.started" | "item.updated")) =>
            {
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
    match scan_strict_terminator(
        &ProviderKind::Claude,
        window,
        TerminatorStrictness::DrainReadiness,
    ) {
        StrictTerminatorScan::ClassifierStopped => Some(true),
        StrictTerminatorScan::ClassifierNeedsPrompt if !window.window_covers_file => None,
        _ => Some(false),
    }
}

impl TuiTurnState {
    pub(crate) fn claude_prompt_id(row: &Value) -> Option<&str> {
        ClaudeRecord::new(row).prompt_id()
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

/// Is this envelope the AUTHORITATIVE per-provider TURN-END terminator
/// (#3016 S3)? Narrower than the "Idle-class" the lenient scan trusts: Codex
/// ONLY `turn.completed` (excludes a mid-turn `agent_message`); Claude ONLY
/// `result` and `system{turn_duration | stop_hook_summary}`. `false` means
/// "Idle-class but not a boundary → keep scanning back".
pub fn envelope_is_turn_end_terminator(provider: &ProviderKind, json: &Value) -> bool {
    match provider {
        ProviderKind::Claude => ClaudeRecord::new(json).turn_end(),
        ProviderKind::Codex => json["type"] == "turn.completed",
        _ => false,
    }
}

/// Cheap "was this a torn write?" check: starts as an object but doesn't end in `}`.
pub(super) fn is_torn_trailing_fragment(trimmed: &str) -> bool {
    let bytes = trimmed.as_bytes();
    bytes.first() == Some(&b'{') && bytes.last() != Some(&b'}')
}

/// A torn trailing partial is safe to skip only when its top-level `type`
/// affirmatively classifies as a known mode/permission marker; reuses the
/// standard observer's field-fragment parser to recognize it pre-flush.
fn partial_is_skippable_housekeeping(provider: &ProviderKind, trimmed: &str) -> bool {
    if !trimmed.trim_start().starts_with('{') {
        return false;
    }
    let Some(type_value) = top_level_string_field_fragment(trimmed, "type") else {
        // Unrecoverable `type` could be the start of a new active envelope: do not skip.
        return false;
    };
    match provider {
        ProviderKind::Claude => is_interactive_mode_housekeeping_type(&type_value),
        // Codex has no equivalent skippable family; stay conservative.
        _ => false,
    }
}

/// Heuristic shape match for `/model` / `/compact` housekeeping, never a
/// turn-state signal. Used only by the torn-write skip above; deliberately
/// narrow so it never matches a real turn-state envelope.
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
