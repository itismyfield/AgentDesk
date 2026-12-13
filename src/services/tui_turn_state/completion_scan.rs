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
    match scan_strict_terminator(provider, &window, strictness, herdr_abort) {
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
    match scan_strict_terminator(provider, &wide, strictness, herdr_abort) {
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
    window: &JsonlTailWindow,
    strictness: TerminatorStrictness,
    herdr_abort: bool,
) -> StrictTerminatorScan {
    let lines = &window.lines;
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
        if *provider == ProviderKind::Claude {
            match claude_classifier_ends_turn(
                &json,
                &lines[..lines.len() - rev_index - 1],
                window.window_covers_file,
            ) {
                Some(true) => return StrictTerminatorScan::ClassifierStopped,
                None => return StrictTerminatorScan::ClassifierNeedsPrompt,
                Some(false) => {}
            }
        }
        if *provider == ProviderKind::Claude
            && TuiTurnState::claude_classifier_task_opener(&json, None).is_some()
        {
            return StrictTerminatorScan::Busy;
        }
        let classified = provider_envelope_turn_state(provider, &json);
        match classified {
            Some(TuiTurnState::Idle) => match strictness {
                // Lenient: any Idle-class envelope proves at-rest.
                TerminatorStrictness::DrainReadiness => return StrictTerminatorScan::Idle,
                // Turn-END-only (#3016 S3): a non-terminator Idle marker is walked past.
                TerminatorStrictness::FinalizeAuthority => {
                    if envelope_is_turn_end_terminator(provider, &json) {
                        return StrictTerminatorScan::Idle;
                    }
                    continue;
                }
            },
            Some(TuiTurnState::Streaming | TuiTurnState::UserSubmitted) => {
                return StrictTerminatorScan::Busy;
            }
            // Housekeeping/unrecognized envelopes are walked past, never idle alone (#3030).
            Some(TuiTurnState::Unknown) | None => continue,
        }
    }
    StrictTerminatorScan::Inconclusive
}

pub(super) fn claude_classifier_stopped(window: &JsonlTailWindow) -> Option<bool> {
    match scan_strict_terminator(
        &ProviderKind::Claude,
        window,
        TerminatorStrictness::DrainReadiness,
        false,
    ) {
        StrictTerminatorScan::ClassifierStopped => Some(true),
        StrictTerminatorScan::ClassifierNeedsPrompt if !window.window_covers_file => None,
        _ => Some(false),
    }
}

impl TuiTurnState {
    pub(crate) const CLAUDE_CLASSIFIER_PREFIX_BYTES: u64 = TURN_STATE_MAX_TAIL_BYTES;

    pub(crate) fn claude_classifier_target<'a>(
        row: &'a Value,
        session: Option<&str>,
    ) -> Option<&'a str> {
        if row["type"] != "system"
            || row["subtype"] != "model_refusal_no_fallback"
            || claude_sidechain_record(row)
            || session
                .zip(row["sessionId"].as_str())
                .is_some_and(|(a, b)| a != b)
        {
            return None;
        }
        row["refusedUserMessageUuid"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
    }

    pub(crate) fn claude_classifier_task_notice(row: &Value) -> bool {
        if row["type"] != "user"
            || row["isMeta"] != true
            || row["origin"]["kind"] != "task-notification"
            || claude_sidechain_record(row)
            || crate::services::tui_prompt_dedupe::is_claude_compact_summary(row)
        {
            return false;
        }
        let text = match &row["message"]["content"] {
            Value::String(text) => Some(text.as_str()),
            Value::Array(blocks) => match blocks.as_slice() {
                [text] if text["type"] == "text" => text["text"].as_str(),
                _ => None,
            },
            _ => None,
        };
        text.and_then(whole_task_notification).is_some()
    }

    pub(crate) fn claude_classifier_task_opener<'a>(
        row: &'a Value,
        session: Option<&str>,
    ) -> Option<&'a str> {
        let native = row["sessionId"]
            .as_str()
            .filter(|id| !id.trim().is_empty())?;
        if session.is_some_and(|expected| expected != native)
            || !Self::claude_classifier_task_notice(row)
        {
            return None;
        }
        row["uuid"]
            .as_str()
            .filter(|id| uuid::Uuid::parse_str(id).is_ok_and(|id| !id.is_nil()))
    }

    pub(crate) fn claude_classifier_step<'a>(
        row: &'a Value,
        session: Option<&str>,
        (opener, boundary): &mut (Option<(String, Option<String>, bool)>, bool),
    ) -> Option<&'a str> {
        let row_session = row["sessionId"].as_str();
        if claude_sidechain_record(row)
            || session
                .zip(row_session)
                .is_some_and(|(known, seen)| known != seen)
        {
            return None;
        }
        let refused = opener.as_ref().and_then(|(id, opener_session, task)| {
            let expected = session.or(opener_session.as_deref());
            Self::claude_classifier_target(row, expected)
                .filter(|target| *target == id && (!*task || row_session == expected))
        });
        if refused.is_some() || envelope_is_turn_end_terminator(&ProviderKind::Claude, row) {
            *opener = None;
            *boundary = true;
        } else if let Some(id) = Self::claude_prompt_id(row) {
            *opener = Some((
                id.to_owned(),
                row_session.or(session).map(str::to_owned),
                false,
            ));
            *boundary = false;
        } else if *boundary && let Some(id) = Self::claude_classifier_task_opener(row, session) {
            *opener = Some((id.to_owned(), row_session.map(str::to_owned), true));
            *boundary = false;
        } else if row["type"] == "assistant"
            || (*boundary && Self::claude_classifier_task_notice(row))
            || (row["isMeta"] != true
                && provider_envelope_turn_state(&ProviderKind::Claude, row)
                    == Some(Self::UserSubmitted))
        {
            *boundary = false;
        }
        refused
    }

    pub fn claude_bound_classifier_refusal(
        session: &str,
        (member, member_end, refusal_start): (&str, u64, u64),
        raw: &[u8],
        primary: bool,
    ) -> serde_json::Result<bool> {
        let mut turn = (None, true);
        let mut offset = 0;
        for bytes in raw.split_inclusive(|byte| *byte == b'\n') {
            let Some(line) = bytes.strip_suffix(b"\n") else {
                return Ok(false);
            };
            let start = offset;
            offset += bytes.len() as u64;
            if line.iter().all(u8::is_ascii_whitespace) {
                if start == 0 || start == refusal_start {
                    return Ok(false);
                }
                continue;
            }
            let value: Value = serde_json::from_slice(line)?;
            if value["sessionId"].as_str().is_some_and(|id| id != session) {
                return Ok(false);
            }
            if start == 0 {
                let prompt = Self::claude_prompt_id(&value).or_else(|| {
                    primary
                        .then(|| Self::claude_classifier_task_opener(&value, Some(session)))
                        .flatten()
                });
                if offset != member_end || prompt != Some(member) {
                    return Ok(false);
                }
            } else if !claude_sidechain_record(&value)
                && (Self::claude_human_prompt(&value)
                    || envelope_is_turn_end_terminator(&ProviderKind::Claude, &value))
            {
                return Ok(false);
            }
            let refused = Self::claude_classifier_step(&value, Some(session), &mut turn);
            if start == refusal_start {
                return Ok(refused == Some(member) && offset == raw.len() as u64);
            }
            if refused.is_some() {
                return Ok(false);
            }
        }
        Ok(false)
    }

    pub(crate) fn claude_prompt_id(row: &Value) -> Option<&str> {
        Self::claude_human_prompt(row)
            .then(|| row["uuid"].as_str())
            .flatten()
            .filter(|id| !id.trim().is_empty())
    }

    pub(crate) fn claude_human_prompt(row: &Value) -> bool {
        if row["type"] != "user"
            || claude_sidechain_record(row)
            || row["isMeta"] == true
            || crate::services::tui_prompt_dedupe::is_claude_compact_summary(row)
            || claude_user_envelope_is_interrupt_marker(row)
        {
            return false;
        }
        match &row["message"]["content"] {
            Value::String(text) => !text.trim().is_empty(),
            Value::Array(blocks) => {
                blocks.iter().any(|block| block["type"] == "text")
                    && !blocks.iter().any(|block| block["type"] == "tool_result")
            }
            _ => false,
        }
    }
}

fn claude_classifier_ends_turn(row: &Value, earlier: &[String], from_start: bool) -> Option<bool> {
    if TuiTurnState::claude_classifier_target(row, None).is_none() {
        return Some(false);
    }
    let mut turn = (None, from_start);
    for line in earlier.iter().filter(|line| !line.trim().is_empty()) {
        let Ok(prior) = serde_json::from_str::<Value>(line) else {
            turn = (None, false);
            continue;
        };
        TuiTurnState::claude_classifier_step(&prior, None, &mut turn);
    }
    let stopped = TuiTurnState::claude_classifier_step(row, None, &mut turn).is_some();
    (stopped || from_start || turn.0.is_some() || turn.1).then_some(stopped)
}

fn whole_task_notification(text: &str) -> Option<()> {
    let mut body = text
        .trim()
        .strip_prefix("<task-notification>")?
        .strip_suffix("</task-notification>")?
        .trim();
    let (mut id, mut status) = (false, false);
    while !body.is_empty() {
        let (tag, content) = body.strip_prefix('<')?.split_once('>')?;
        let close = format!("</{tag}>");
        let (value, next) = content.split_once(close.as_str())?;
        let value = value.trim();
        match tag {
            "task-id" | "task_id"
                if !id
                    && !value.is_empty()
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) =>
            {
                id = true
            }
            "status"
                if !status
                    && matches!(
                        value,
                        "completed"
                            | "done"
                            | "finished"
                            | "success"
                            | "failed"
                            | "error"
                            | "killed"
                            | "aborted"
                            | "stopped"
                            | "cancelled"
                            | "canceled"
                            | "timed_out"
                    ) =>
            {
                status = true
            }
            "tool-use-id" | "tool_use_id" | "output-file" | "output_file" | "summary"
            | "result" | "usage" | "duration" => {}
            _ => return None,
        }
        body = next.trim_start();
    }
    (id && status).then_some(())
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

fn provider_envelope_turn_state(provider: &ProviderKind, json: &Value) -> Option<TuiTurnState> {
    match provider {
        ProviderKind::Claude => claude_envelope_turn_state(json),
        ProviderKind::Codex => codex_envelope_turn_state(json),
        _ => None,
    }
}

/// Is this envelope the AUTHORITATIVE per-provider TURN-END terminator
/// (#3016 S3)? Narrower than the "Idle-class" the lenient scan trusts: Codex
/// ONLY `turn.completed` (excludes a mid-turn `agent_message`); Claude ONLY
/// `result` and `system{turn_duration | stop_hook_summary}`. `false` means
/// "Idle-class but not a boundary → keep scanning back".
pub fn envelope_is_turn_end_terminator(provider: &ProviderKind, json: &Value) -> bool {
    let Some(type_str) = json.get("type").and_then(Value::as_str) else {
        return false;
    };
    match provider {
        ProviderKind::Codex => type_str == "turn.completed",
        ProviderKind::Claude => match type_str {
            "result" => true,
            // #3221: an interrupt marker is a genuine turn boundary too.
            "user" => claude_user_envelope_is_interrupt_marker(json),
            "system" => matches!(
                json.get("subtype").and_then(Value::as_str),
                Some("turn_duration" | "stop_hook_summary")
            ),
            _ => false,
        },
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
