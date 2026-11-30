//! Claude's standard transcript walk, read past `Unknown` session markers only to a running tool;
//! a busy writer's walk also reaches a prompt or tool result still owed a reply.
use super::*;
use std::collections::BTreeSet;
use std::sync::Mutex;

/// A completed reply survives a tail that opens no turn, or a finished idle compaction; old
/// terminals across a session marker still cannot prove Idle, and a pending tool call streams.
pub(super) fn observe(path: &Path) -> TuiTurnState {
    let Some((window, open)) = window(path, decides) else {
        return TuiTurnState::Unknown;
    };
    let state = match walk(
        &window,
        claude_envelope_turn_state,
        claude_partial_turn_state,
    ) {
        // A terminal beneath a compaction its notice has not closed yet proves nothing.
        TuiTurnState::Idle if open => TuiTurnState::Unknown,
        state => state,
    };
    if matches!(
        state,
        TuiTurnState::Unknown | TuiTurnState::Streaming | TuiTurnState::UserSubmitted
    ) && completed_tail(&window)
    {
        return TuiTurnState::Idle;
    }
    if state != TuiTurnState::Unknown {
        return state;
    }
    match walk(&window, past_marker_envelope, past_marker_partial) {
        TuiTurnState::Streaming => TuiTurnState::Streaming,
        _ => TuiTurnState::Unknown,
    }
}

/// The widest tail a turn-state read loads before calling the state unknown.
const MAX_DECIDING_TAIL_BYTES: u64 = 4 * 1024 * 1024;

/// The recent records with each idle compaction its notice closed taken out, and whether one is
/// still open, read further back while nothing decides; `None` when nothing in reach does.
fn window(path: &Path, decides: fn(&JsonlTailWindow) -> bool) -> Option<(JsonlTailWindow, bool)> {
    tool_open::widen(path, MAX_DECIDING_TAIL_BYTES, |mut window| {
        window.lines.retain(|line| !line.trim().is_empty());
        let records: Vec<Value> = window
            .lines
            .iter()
            .map(|line| serde_json::from_str(line).unwrap_or(Value::Null))
            .collect();
        // A torn last line cannot close a compaction it may belong to, so it is read after it.
        let torn = records.last().is_some_and(Value::is_null);
        let (closed, open) = closed_compactions(&records[..records.len() - usize::from(torn)]);
        let mut closed = closed.into_iter();
        window.lines.retain(|_| closed.next() != Some(true));
        // What a torn or compacting tail answers stands; older records cannot settle it.
        let settled = torn || open || window.window_covers_file || decides(&window);
        (settled && window.lines.is_empty() == records.is_empty()).then_some((window, open))
    })
}

/// Whether some record ends the walk over `window`, be it only a session marker.
fn decides(window: &JsonlTailWindow) -> bool {
    let state = walk(
        window,
        |json| claude_envelope_turn_state(json).and(Some(TuiTurnState::Streaming)),
        |line| claude_partial_turn_state(line).and(Some(TuiTurnState::Streaming)),
    );
    state != TuiTurnState::Unknown
}

/// As `decides` for the busy writer, whose walk past the markers can only answer busy.
fn decides_running(window: &JsonlTailWindow) -> bool {
    let state = walk(
        window,
        |json| past_marker_running(json).and(Some(TuiTurnState::Streaming)),
        |line| past_marker_partial(line).and(Some(TuiTurnState::Streaming)),
    );
    state != TuiTurnState::Unknown
}

fn completed_tail(window: &JsonlTailWindow) -> bool {
    let mut metadata = false;
    for line in window.lines.iter().rev() {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            return false;
        };
        if completed_reply(&record) {
            return metadata;
        }
        if !passes(&record) {
            return false;
        }
        metadata = true;
    }
    false
}

/// Which `records` belong to an idle compaction its notice closed, up to that notice itself, which
/// stays as metadata; and whether one is still open after the last record.
pub(crate) fn closed_compactions(records: &[Value]) -> (Vec<bool>, bool) {
    let (mut compaction, mut open) = (IdleCompaction::default(), None);
    let mut closed = vec![false; records.len()];
    for (index, record) in records.iter().enumerate() {
        match compaction.step(record) {
            CompactionStep::Open => open = Some(index),
            CompactionStep::Closed => closed[open.take().unwrap_or(index)..index].fill(true),
            CompactionStep::Broken => open = None,
            CompactionStep::Outside | CompactionStep::Inside => {}
        }
    }
    (closed, open.is_some())
}

/// A record's place in an idle compaction read forward: its boundary opens it, and its summary
/// and any record that opens no turn may follow until the idle-compaction notice closes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompactionStep {
    Outside,
    Open,
    Inside,
    Closed,
    Broken,
}

/// Both Claude readers share this, so a compaction no notice closed stays conversation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum IdleCompaction {
    #[default]
    Outside,
    Boundary,
    Summary,
}

impl IdleCompaction {
    pub(crate) fn step(&mut self, record: &Value) -> CompactionStep {
        let (next, step) = match *self {
            Self::Outside
                if record["type"] == "system" && record["subtype"] == "compact_boundary" =>
            {
                (Self::Boundary, CompactionStep::Open)
            }
            Self::Outside => (Self::Outside, CompactionStep::Outside),
            Self::Boundary if record["isCompactSummary"] == true => {
                (Self::Summary, CompactionStep::Inside)
            }
            Self::Summary if idle_compaction_notice(record) => {
                (Self::Outside, CompactionStep::Closed)
            }
            // Its own summary stays inside; a session marker breaks it as an opener does.
            open if (record["type"] == "user" && record["isCompactSummary"] == true)
                || !(record["type"] == "permission-mode" || opens_turn(record)) =>
            {
                note_unlisted(record);
                (open, CompactionStep::Inside)
            }
            _ => (Self::Outside, CompactionStep::Broken),
        };
        *self = next;
        step
    }
}

/// Whether a record opens or continues a turn. Claude names its bookkeeping anew in every version,
/// so only these end what a completed reply or a compaction proved; any other kind is bookkeeping.
fn opens_turn(record: &Value) -> bool {
    let attachment = &record["attachment"];
    if record["type"].as_str().is_some() {
        return false;
    }
    match record["type"].as_str() {
        Some("assistant" | "user" | "progress" | "result") | None => true,
        // Claude can write a turn's request records before the user record that starts it.
        Some(kind) if kind.starts_with("api-request") => true,
        Some("system") => matches!(
            record["subtype"].as_str(),
            Some("compact_boundary" | "scheduled_task_fire" | "api_error")
        ),
        Some("attachment") => match attachment["type"].as_str() {
            Some("poll_events") => true,
            Some("hook_additional_context" | "hook_blocking_error") => {
                attachment["hookEvent"] == "Stop"
            }
            _ => stop_continues(attachment),
        },
        Some(_) => false,
    }
}

/// A record a completed reply survives: it opens no turn and ends none. A kind `idle_metadata`
/// does not list is logged the first time it passes.
pub(crate) fn passes(record: &Value) -> bool {
    let quiet =
        !opens_turn(record) && claude_envelope_turn_state(record) != Some(TuiTurnState::Idle);
    if quiet {
        note_unlisted(record);
    }
    quiet
}

/// Logs each kind `idle_metadata` does not list, once per process: its type, subtype and
/// attachment kind, never its body.
fn note_unlisted(record: &Value) {
    static SEEN: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    if idle_metadata(record) {
        return;
    }
    let name = |at: &str| record.pointer(at).and_then(Value::as_str).unwrap_or("-");
    let kind = [name("/type"), name("/subtype"), name("/attachment/type")].join("/");
    // Bounded: the names come from the transcript.
    if SEEN
        .lock()
        .is_ok_and(|mut seen| seen.len() < 256 && seen.insert(kind.clone()))
    {
        tracing::info!(kind, "unlisted Claude record passed as bookkeeping");
    }
}

/// Claude appends this notice only after an idle or away compaction has finished.
fn idle_compaction_notice(record: &Value) -> bool {
    record["type"] == "system"
        && record["subtype"] == "informational"
        && record["content"]
            .as_str()
            .is_some_and(|content| content.contains("\"idleCompaction\""))
}

pub(crate) fn completed_reply(record: &Value) -> bool {
    record["type"] == "assistant"
        && record["message"]["stop_reason"] == "end_turn"
        && !requests_tool(record)
}

/// The bookkeeping kinds named so far. A completed reply survives unnamed kinds as well; a name
/// only keeps a kind out of the log and lets a file still awaiting its first input stay empty.
pub(crate) fn idle_metadata(record: &Value) -> bool {
    match record["type"].as_str() {
        Some(
            "file-history-snapshot"
            | "queue-operation"
            | "last-prompt"
            | "ai-title"
            | "mode"
            | "permission-mode"
            | "session-owner"
            | "atis-latch"
            | "cost-state"
            | "tools-used"
            | "pr-link"
            | "frame-link"
            | "repl-mode"
            | "data-flow-records"
            | "derived-from",
        ) => true,
        // An away recap is Claude's out-of-turn summary of a long idle, not a turn record.
        Some("system") => matches!(
            record["subtype"].as_str(),
            Some("informational" | "away_summary")
        ),
        Some("attachment") => {
            let attachment = &record["attachment"];
            // Files and skills a compaction or resume re-attaches carry no turn of their own.
            !stop_continues(attachment)
                && matches!(
                    attachment["type"].as_str(),
                    Some(
                        "agent_listing_delta"
                            | "skill_listing"
                            | "mcp_instructions_delta"
                            | "environment"
                            | "model"
                            | "language"
                            | "hook_success"
                            | "todo_reminder"
                            | "queued_command"
                            | "file"
                            | "compact_file_reference"
                            | "invoked_skills"
                    )
                )
        }
        _ => false,
    }
}

/// Stop can persist added context before its next user record reaches the log.
fn stop_continues(attachment: &Value) -> bool {
    attachment["type"] == "hook_success"
        && attachment["hookEvent"] == "Stop"
        && attachment["stdout"]
            .as_str()
            .and_then(|stdout| serde_json::from_str::<Value>(stdout).ok())
            .is_some_and(|output| {
                output["hookSpecificOutput"]["hookEventName"] == "Stop"
                    && output["hookSpecificOutput"]["additionalContext"]
                        .as_str()
                        .is_some_and(|context| !context.is_empty())
            })
}

/// For a writer that adds input to a running turn: past the markers Claude writes after each
/// prompt, a typed prompt or tool result is also still running. Never a new Idle.
pub(super) fn observe_running(path: &Path) -> TuiTurnState {
    let Some((window, open)) = window(path, decides_running) else {
        return TuiTurnState::Unknown;
    };
    let state = match walk(
        &window,
        claude_envelope_turn_state,
        claude_partial_turn_state,
    ) {
        TuiTurnState::Idle if open => TuiTurnState::Unknown,
        state => state,
    };
    if state != TuiTurnState::Unknown {
        return state;
    }
    match walk(&window, past_marker_running, past_marker_partial) {
        state if state.is_busy() => state,
        _ => TuiTurnState::Unknown,
    }
}

/// `past_marker_envelope`, which also keeps a user record unless it is a local command, meta or
/// compaction summary, none of which starts a model reply.
fn past_marker_running(json: &Value) -> Option<TuiTurnState> {
    let reply_owed = || {
        let flag = |key| json.get(key).and_then(Value::as_bool) == Some(true);
        let text = json.pointer("/message/content").and_then(Value::as_str);
        !flag("isMeta")
            && !flag("isCompactSummary")
            && !text.is_some_and(|text| {
                text.starts_with("<local-command-") || text.starts_with("<command-")
            })
    };
    match claude_envelope_turn_state(json)? {
        TuiTurnState::UserSubmitted if reply_owed() => Some(TuiTurnState::UserSubmitted),
        _ => past_marker_envelope(json),
    }
}

fn walk(
    window: &JsonlTailWindow,
    classify: fn(&Value) -> Option<TuiTurnState>,
    classify_partial: fn(&str) -> Option<TuiTurnState>,
) -> TuiTurnState {
    observe_jsonl_window_turn_state(
        window,
        classify,
        classify_partial,
        MalformedJsonlLinePolicy::FallbackToPrevious,
        false,
    )
}

/// Skips the markers; any other decisive record ends the walk as Unknown unless it requests a tool.
fn past_marker_envelope(json: &Value) -> Option<TuiTurnState> {
    match claude_envelope_turn_state(json)? {
        TuiTurnState::Unknown => None,
        TuiTurnState::Streaming if requests_tool(json) => Some(TuiTurnState::Streaming),
        _ => Some(TuiTurnState::Unknown),
    }
}

/// A torn line cannot show a tool call, so past the markers it only ends the walk.
fn past_marker_partial(line: &str) -> Option<TuiTurnState> {
    match claude_partial_turn_state(line)? {
        TuiTurnState::Unknown => None,
        _ => Some(TuiTurnState::Unknown),
    }
}

/// An assistant record with a `tool_use` block: the tool runs until its result record lands, while
/// a finished reply (`end_turn`) may still be waiting on its stop-hook terminator.
fn requests_tool(json: &Value) -> bool {
    json.pointer("/message/content")
        .and_then(Value::as_array)
        .is_some_and(|blocks| {
            blocks
                .iter()
                .any(|block| block.get("type").and_then(Value::as_str) == Some("tool_use"))
        })
}

#[cfg(test)]
#[path = "claude_meta_tests.rs"]
mod tests;
