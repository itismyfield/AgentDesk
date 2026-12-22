use super::*;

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
        false,
    )
}

/// Stricter turn-END-only sibling of [`jsonl_strict_terminator_idle`], used
/// only by the finalize `Done` decision (#3016 S3). Unlike the lenient probe,
/// this accepts only the authoritative TURN-END terminator (see
/// [`envelope_is_turn_end_terminator`]) — a completed `agent_message` (Codex
/// can write one mid-turn) is walked past, not treated as Busy.
pub fn jsonl_turn_end_terminator_idle(provider: &ProviderKind, path: &Path) -> bool {
    jsonl_completion_scan_idle(provider, path)
}

/// Finalizer/gate authority entry point: only authoritative terminators prove completion.
pub fn jsonl_completion_scan_idle(provider: &ProviderKind, path: &Path) -> bool {
    scan_strict_terminator_idle_with_strictness(
        provider,
        path,
        TerminatorStrictness::FinalizeAuthority,
        false,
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
                    false,
                ))
            && observed() == Some((modified, eof))
    })
}

/// Shared windowed reverse-scan driver for the lenient and turn-END-only
/// probes; `herdr_abort` is the caller's Herdr policy for a Codex abort.
fn scan_strict_terminator_idle_with_strictness(
    provider: &ProviderKind,
    path: &Path,
    strictness: TerminatorStrictness,
    herdr_abort: bool,
) -> bool {
    let Ok(window) = read_recent_jsonl_window(path, TURN_STATE_TAIL_BYTES) else {
        // A read error cannot prove the turn has ended → conservative Busy.
        return false;
    };
    match scan_strict_terminator(
        provider,
        &window.lines,
        strictness,
        herdr_abort,
        window.window_covers_file,
    ) {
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
    match scan_strict_terminator(
        provider,
        &wide.lines,
        strictness,
        herdr_abort,
        wide.window_covers_file,
    ) {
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
    /// Only the authoritative TURN terminator counts. Used by [`jsonl_turn_end_terminator_idle`].
    FinalizeAuthority,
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
    lines: &[String],
    strictness: TerminatorStrictness,
    herdr_abort: bool,
    window_covers_file: bool,
) -> StrictTerminatorScan {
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
        if herdr_abort
            && codex_abort_ends_turn(provider, &json, &lines[..lines.len() - rev_index - 1])
        {
            return StrictTerminatorScan::Idle;
        }
        let claude = (*provider == ProviderKind::Claude).then(|| ClaudeRecord::new(&json));
        if let Some(row) = claude
            && (row.is_api_refusal() || row.classifier_target(None).is_some())
        {
            return claude_classifier_ends_turn(
                row,
                &lines[..lines.len() - rev_index - 1],
                window_covers_file,
            );
        }
        let classified = match provider {
            ProviderKind::Claude => claude.and_then(ClaudeRecord::turn_state),
            ProviderKind::Codex => codex_envelope_turn_state(&json),
            _ => None,
        };
        match classified {
            Some(TuiTurnState::Idle) => match strictness {
                // Lenient: any Idle-class envelope proves at-rest.
                TerminatorStrictness::DrainReadiness => return StrictTerminatorScan::Idle,
                TerminatorStrictness::RelayInactivity if *provider == ProviderKind::Codex => {
                    return match json["type"].as_str() {
                        Some("turn.completed" | "event_msg") => StrictTerminatorScan::Idle,
                        _ => StrictTerminatorScan::Busy,
                    };
                }
                TerminatorStrictness::FinalizeAuthority | TerminatorStrictness::RelayInactivity => {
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
    StrictTerminatorScan::Inconclusive
}

pub(super) fn claude_classifier_stopped(window: &JsonlTailWindow) -> Option<bool> {
    match scan_strict_terminator(
        &ProviderKind::Claude,
        &window.lines,
        TerminatorStrictness::DrainReadiness,
        false,
        window.window_covers_file,
    ) {
        StrictTerminatorScan::ClassifierStopped => Some(true),
        StrictTerminatorScan::ClassifierNeedsPrompt if !window.window_covers_file => None,
        _ => Some(false),
    }
}

impl TuiTurnState {
    pub(crate) fn claude_classifier_target<'a>(
        row: &'a Value,
        session: Option<&str>,
    ) -> Option<&'a str> {
        ClaudeRecord::new(row).classifier_target(session)
    }

    pub fn claude_is_api_refusal(row: &Value) -> bool {
        ClaudeRecord::new(row).is_api_refusal()
    }

    pub(crate) fn claude_prompt_id(row: &Value) -> Option<&str> {
        ClaudeRecord::new(row).prompt_id()
    }
}

fn claude_classifier_ends_turn(
    row: ClaudeRecord<'_>,
    earlier: &[String],
    window_covers_file: bool,
) -> StrictTerminatorScan {
    let mut rows = Vec::new();
    let mut boundary = false;
    let mut busy = false;
    for line in earlier.iter().rev().filter(|line| !line.trim().is_empty()) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return StrictTerminatorScan::Busy;
        };
        let prior = ClaudeRecord::new(&value);
        if prior.sidechain {
            continue;
        }
        if prior.turn_end() {
            if row
                .session_id()
                .zip(prior.session_id())
                .is_none_or(|(a, b)| a == b)
            {
                boundary = true;
                break;
            }
            continue;
        }
        busy |= matches!(
            prior.turn_state(),
            Some(TuiTurnState::Streaming | TuiTurnState::UserSubmitted)
        );
        if prior.prompt_id().is_some()
            || prior.root_output()
            || prior.is_api_refusal()
            || prior.classifier_target(None).is_some()
        {
            rows.push(value);
        }
    }
    if !boundary && !window_covers_file {
        return StrictTerminatorScan::ClassifierNeedsPrompt;
    }
    let mut prompts = ClaudeRefusalPrompts::default();
    for value in rows.iter().rev() {
        let _ = prompts.observe(ClaudeRecord::new(value));
    }
    let _ = prompts.observe(row);
    if prompts.stopped() {
        StrictTerminatorScan::ClassifierStopped
    } else if busy || prompts.has_prompt() {
        StrictTerminatorScan::Busy
    } else if boundary {
        StrictTerminatorScan::Idle
    } else {
        StrictTerminatorScan::Inconclusive
    }
}

/// Under settlement and a caller's Herdr policy, a Codex `turn_aborted` ends the latest
/// `task_started` only when both name the same turn; an unnamed record ends nothing.
fn codex_abort_ends_turn(provider: &ProviderKind, json: &Value, earlier: &[String]) -> bool {
    use crate::services::provider::cancel_token_claude_interrupt::herdr_stop_settlement_available;
    let event = |json: &Value, kind: &str| {
        json.get("type").and_then(Value::as_str) == Some("event_msg")
            && json.pointer("/payload/type").and_then(Value::as_str) == Some(kind)
    };
    let turn_id = |json: &Value| {
        let payload = json.get("payload")?;
        crate::services::agent_protocol::codex_payload_turn_id(payload).map(str::to_owned)
    };
    if *provider != ProviderKind::Codex
        || !herdr_stop_settlement_available()
        || !event(json, "turn_aborted")
    {
        return false;
    }
    let started = earlier.iter().rev().find_map(|line| {
        let json = serde_json::from_str::<Value>(line.trim()).ok()?;
        event(&json, "task_started").then(|| turn_id(&json))
    });
    let aborted = turn_id(json);
    crate::services::agent_protocol::same_codex_turn(
        started.flatten().as_deref(),
        aborted.as_deref(),
    )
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
    use crate::services::provider::cancel_token_claude_interrupt::HERDR_SETTLEMENT_OVERRIDE;

    fn ends(provider: ProviderKind, lines: &[serde_json::Value]) -> bool {
        scan(provider, lines, true)
    }

    /// The scan under a caller's abort policy; `false` is the public finalizer entry's.
    fn scan(provider: ProviderKind, lines: &[serde_json::Value], herdr: bool) -> bool {
        let file = tempfile::NamedTempFile::new().unwrap();
        let body: Vec<String> = lines.iter().map(ToString::to_string).collect();
        std::fs::write(file.path(), body.join("\n")).unwrap();
        if !herdr {
            return jsonl_completion_scan_idle(&provider, file.path());
        }
        let strictness = TerminatorStrictness::FinalizeAuthority;
        scan_strict_terminator_idle_with_strictness(&provider, file.path(), strictness, true)
    }

    #[test]
    fn recorded_refusal_ends_only_its_own_prompt_in_completion_scan() {
        let prompt = |id: &str| {
            serde_json::json!({
                "type": "user", "uuid": id, "sessionId": "s", "message": {"content": "prompt"}
            })
        };
        let keyed = serde_json::json!({
            "type": "system", "subtype": "model_refusal_no_fallback",
            "sessionId": "s", "refusedUserMessageUuid": "u1"
        });
        let api = serde_json::json!({
            "type": "assistant", "sessionId": "s", "isApiErrorMessage": true,
            "message": {"stop_reason": "refusal"}
        });
        let scan_window = |rows: &[Value], full| {
            let lines: Vec<String> = rows.iter().map(ToString::to_string).collect();
            scan_strict_terminator(
                &ProviderKind::Claude,
                &lines,
                TerminatorStrictness::FinalizeAuthority,
                false,
                full,
            )
        };
        let verdict = |rows: &[Value]| scan_window(rows, true);
        assert_eq!(
            verdict(&[prompt("u1"), api.clone()]),
            StrictTerminatorScan::ClassifierStopped
        );
        assert_eq!(
            verdict(&[prompt("u1"), keyed.clone(), api.clone()]),
            StrictTerminatorScan::ClassifierStopped
        );
        assert_eq!(
            verdict(&[prompt("u1"), prompt("u2"), api.clone()]),
            StrictTerminatorScan::Busy
        );
        assert_eq!(
            verdict(&[prompt("u1"), prompt("u2"), keyed, api.clone(), api.clone()]),
            StrictTerminatorScan::Busy
        );
        assert_eq!(
            scan_window(&[prompt("u2"), api.clone()], false),
            StrictTerminatorScan::ClassifierNeedsPrompt
        );
        assert_eq!(
            scan_window(
                &[
                    serde_json::json!({"type": "system", "subtype": "turn_duration", "sessionId": "s"}),
                    prompt("u2"),
                    api.clone(),
                ],
                false
            ),
            StrictTerminatorScan::ClassifierStopped
        );
        for (field, value) in [
            ("isApiErrorMessage", serde_json::json!("true")),
            ("isApiErrorMessage", serde_json::json!(false)),
            ("isSidechain", serde_json::json!(true)),
            ("sessionId", serde_json::json!("foreign")),
        ] {
            let mut suspect = api.clone();
            suspect[field] = value;
            assert_eq!(
                verdict(&[prompt("u1"), suspect]),
                StrictTerminatorScan::Busy,
                "{field}"
            );
        }
        let mut wrong_reason = api;
        wrong_reason["message"]["stop_reason"] = serde_json::json!("end_turn");
        assert_eq!(
            verdict(&[prompt("u1"), wrong_reason]),
            StrictTerminatorScan::Busy
        );
    }

    fn codex(kind: &str, turn_id: Option<&str>) -> serde_json::Value {
        serde_json::json!({"type": "event_msg", "payload": {"type": kind, "turn_id": turn_id}})
    }

    /// Under settlement a Herdr caller's scan ends a Codex turn on its own abort, as Claude's interrupt
    /// does; a foreign, unnamed or blank abort, settlement off or a non-Herdr caller ends nothing.
    #[test]
    fn a_turns_own_abort_ends_it_for_the_completion_scan() {
        let started = codex("task_started", Some("t1"));
        let tail = codex("token_count", None);
        let aborted = |turn_id| {
            [
                started.clone(),
                codex("turn_aborted", turn_id),
                tail.clone(),
            ]
        };
        assert!(ends(ProviderKind::Codex, &aborted(Some("t1"))));
        assert!(!ends(ProviderKind::Codex, &aborted(Some("t0"))));
        assert!(!ends(ProviderKind::Codex, &aborted(None)));
        for unnamed in [None, Some(""), Some(" \t ")] {
            let pair = [
                codex("task_started", unnamed),
                codex("turn_aborted", unnamed),
            ];
            assert!(!ends(ProviderKind::Codex, &pair), "{unnamed:?}");
        }
        let interrupt = serde_json::json!({"type": "user", "message": {"role": "user",
            "content": [{"type": "text", "text": "[Request interrupted by user]"}]}});
        assert!(ends(ProviderKind::Claude, &[interrupt]));
        assert!(!scan(ProviderKind::Codex, &aborted(Some("t1")), false));
        HERDR_SETTLEMENT_OVERRIDE.set(false);
        let without_settlement = ends(ProviderKind::Codex, &aborted(Some("t1")));
        HERDR_SETTLEMENT_OVERRIDE.set(true);
        assert!(!without_settlement);
    }
}
