//! Claude's standard transcript walk can reach a completed reply or running tool beneath session
//! markers. A busy writer's walk also reaches a prompt or tool result still owed a reply.
use super::*;
use std::collections::BTreeSet;
use std::sync::Mutex;

/// A completed reply survives a non-conversation tail or finished idle compaction; old terminals
/// across a session marker still cannot prove Idle, while a pending tool call remains Streaming.
pub(super) fn observe(path: &Path) -> TuiTurnState {
    let Some((window, open, _)) = window(path, decides) else {
        return TuiTurnState::Unknown;
    };
    let state = match walk(
        &window,
        claude_envelope_turn_state,
        claude_partial_turn_state,
    ) {
        // A terminal beneath an unfinished compaction proves nothing.
        TuiTurnState::Idle if open => TuiTurnState::Unknown,
        state => state,
    };
    if matches!(
        state,
        TuiTurnState::Unknown | TuiTurnState::Streaming | TuiTurnState::UserSubmitted
    ) && !open
        && completed_reply_at_tail(path, &window, false)
    {
        return TuiTurnState::Idle;
    }
    if state != TuiTurnState::Unknown {
        return state;
    }
    match walk(&window, past_marker_envelope, past_marker_partial) {
        state if state.is_busy() => state,
        _ => TuiTurnState::Unknown,
    }
}

/// The widest tail a turn-state read loads before calling the state unknown.
const MAX_DECIDING_TAIL_BYTES: u64 = 4 * 1024 * 1024;

/// The recent records with proven closed compactions taken out, and whether one is
/// still open, read further back while nothing decides; `None` when nothing in reach does.
fn window(
    path: &Path,
    decides: fn(&JsonlTailWindow) -> bool,
) -> Option<(JsonlTailWindow, bool, bool)> {
    tool_open::widen(path, MAX_DECIDING_TAIL_BYTES, |mut window| {
        window.lines.retain(|line| !line.trim().is_empty());
        let records: Vec<Value> = window
            .lines
            .iter()
            .map(|line| serde_json::from_str(line).unwrap_or(Value::Null))
            .collect();
        // A torn last line cannot close a compaction it may belong to, so it is read after it.
        let torn = records.last().is_some_and(Value::is_null);
        let complete = &records[..records.len() - usize::from(torn)];
        if !window.window_covers_file
            && complete
                .iter()
                .find(|row| {
                    boundary(row)
                        || (row["type"] == "user" && !claude_sidechain_record(row))
                        || claude_envelope_turn_state(row)
                            .is_some_and(|state| state != TuiTurnState::Unknown)
                })
                .is_some_and(IdleCompaction::fragment)
        {
            return None;
        }
        let (closed, mut scan) = scan_compactions(complete);
        if scan.manual {
            if torn {
                return Some(None);
            }
            // A compact cannot turn an earlier API request or Stop continuation into a terminal.
            if let Some(work) = complete.iter().zip(&closed).rposition(|(row, skip)| {
                !skip && opens_turn(row) && claude_envelope_turn_state(row).is_none()
            }) {
                scan.floor = scan.floor.max(work);
            }
            let mut ids = complete.iter().filter_map(|row| {
                row["sessionId"]
                    .as_str()
                    .or_else(|| row["session_id"].as_str())
            });
            if let Some(first) = ids.next()
                && ids.any(|id| id != first)
            {
                return Some(None);
            }
        }
        let compacted = scan.floor > 0 || closed.iter().any(|skip| *skip);
        let mut rows = closed.into_iter().enumerate();
        window
            .lines
            .retain(|_| rows.next().is_none_or(|(i, skip)| !skip && i >= scan.floor));
        super::completion_scan::claude_classifier_stopped(&window)?;
        let settled =
            torn || scan.open || scan.floor > 0 || window.window_covers_file || decides(&window);
        (settled && window.lines.is_empty() == records.is_empty())
            .then_some(Some((window, scan.open, compacted)))
    })
    .flatten()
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

fn completed_reply_at_tail(path: &Path, window: &JsonlTailWindow, require_close: bool) -> bool {
    completed_tail(window, require_close).unwrap_or_else(|| {
        tool_open::widen(path, MAX_DECIDING_TAIL_BYTES, |wider| {
            completed_tail(&wider, require_close)
        })
        .unwrap_or(false)
    })
}

/// `None` asks for more bytes when the cut tail contains only metadata.
fn completed_tail(window: &JsonlTailWindow, require_close: bool) -> Option<bool> {
    let mut metadata = false;
    let mut closed = false;
    let mut close_confirmed = false;
    let mut native = None;
    for line in window
        .lines
        .iter()
        .rev()
        .filter(|line| !line.trim().is_empty())
    {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            return Some(false);
        };
        if claude_sidechain_record(&record) {
            continue;
        }
        if let Some(id) = record["sessionId"]
            .as_str()
            .or_else(|| record["session_id"].as_str())
        {
            if native.as_deref().is_some_and(|seen| seen != id) {
                return Some(false);
            }
            native.get_or_insert_with(|| id.to_owned());
        }
        if completed_reply(&record) {
            return Some(metadata && (close_confirmed || (!require_close && !closed)));
        }
        // Claude can write its stop summary and duration between the finished reply
        // and the session markers. Require the reply itself across those markers.
        let closing = reply_close_metadata(&record);
        if !closing && !idle_metadata(&record) {
            if !opens_turn(&record) {
                note_unlisted(&record);
            }
            return Some(false);
        }
        metadata = true;
        closed |= closing;
        close_confirmed |= measured_turn_duration(&record) || quiet_stop_summary(&record).is_some();
    }
    window.window_covers_file.then_some(false)
}

pub(crate) fn measured_turn_duration(record: &Value) -> bool {
    record["type"] == "system"
        && record["subtype"] == "turn_duration"
        && record["durationMs"].as_u64().is_some()
}

pub(crate) fn quiet_stop_summary(record: &Value) -> Option<&str> {
    let empty = |key: &str| record[key].as_array().is_some_and(Vec::is_empty);
    (record["type"] == "system"
        && record["subtype"] == "stop_hook_summary"
        && record["preventedContinuation"] == false
        && empty("hookErrors")
        && (record["hookAdditionalContext"].is_null() || empty("hookAdditionalContext"))
        && (record["stopReason"].is_null() || record["stopReason"] == ""))
        .then(|| record["toolUseID"].as_str())
        .flatten()
        .filter(|id| !id.is_empty())
}

fn reply_close_metadata(record: &Value) -> bool {
    record["type"] == "system"
        && matches!(
            record["subtype"].as_str(),
            Some("stop_hook_summary" | "turn_duration")
        )
}

#[derive(Default)]
struct CompactionScan {
    open: bool,
    manual: bool,
    // A terminal before this turn opener cannot settle the raw transcript walk.
    floor: usize,
}

pub(crate) fn closed_compactions(records: &[Value]) -> (Vec<bool>, bool) {
    let (closed, scan) = scan_compactions(records);
    (closed, scan.open)
}

fn scan_compactions(records: &[Value]) -> (Vec<bool>, CompactionScan) {
    let mut compaction = IdleCompaction::default();
    let mut scan = CompactionScan::default();
    let mut start: usize = 0;
    let mut closed = vec![false; records.len()];
    for (index, record) in records.iter().enumerate() {
        match compaction.step(record) {
            CompactionStep::Broken if records[start]["compactMetadata"]["trigger"] == "manual" => {
                scan.floor = index;
                scan.manual = false;
            }
            CompactionStep::Open => start = index,
            CompactionStep::Closed => closed[start..index].fill(true),
            CompactionStep::ManualClosed => {
                closed[start..=index].fill(true);
                scan.manual = true;
            }
            CompactionStep::Quiet => closed[index] = record["type"] != "permission-mode",
            _ => {}
        }
    }
    scan.open = !matches!(
        compaction,
        IdleCompaction::Outside | IdleCompaction::Quiet { .. }
    );
    (closed, scan)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompactionStep {
    Outside,
    Open,
    Inside,
    Closed,
    ManualClosed,
    Quiet,
    Broken,
}

#[derive(Default)]
pub(crate) enum IdleCompaction {
    #[default]
    Outside,
    Boundary {
        manual: bool,
    },
    Summary {
        manual: bool,
    },
    Command {
        prompt: Value,
    },
    Quiet {
        after_mode: bool,
    },
}

fn boundary(record: &Value) -> bool {
    !claude_sidechain_record(record)
        && record["type"] == "system"
        && record["subtype"] == "compact_boundary"
}

fn user_text(record: &Value) -> &str {
    if record["type"] == "user" {
        record["message"]["content"].as_str().unwrap_or("").trim()
    } else {
        ""
    }
}

const COMPACT: &str = "<command-name>/compact</command-name>";

fn compact_stdout(text: &str) -> bool {
    text.strip_prefix("<local-command-stdout>")
        .and_then(|body| body.strip_suffix("</local-command-stdout>"))
        .is_some_and(|body| {
            crate::services::codex_tui::input::strip_ansi_escape_sequences(body)
                .trim()
                .starts_with("Compacted (")
        })
}

impl IdleCompaction {
    pub(crate) fn fragment(record: &Value) -> bool {
        let text = user_text(record);
        record["type"] == "user"
            && (record["isCompactSummary"] == true
                || text.starts_with(COMPACT)
                || text.starts_with("<local-command-caveat>")
                || compact_stdout(text))
    }

    /// Unknown bookkeeping can preserve an existing end, but cannot supply one.
    pub(crate) fn bookkeeping(record: &Value) -> bool {
        if opens_turn(record) {
            return false;
        }
        note_unlisted(record);
        true
    }

    pub(crate) fn step(&mut self, record: &Value) -> CompactionStep {
        use CompactionStep as Step;
        if claude_sidechain_record(record) {
            return Step::Outside;
        }
        let text = user_text(record);
        match self {
            Self::Outside | Self::Quiet { .. } if boundary(record) => {
                *self = Self::Boundary {
                    manual: record["compactMetadata"]["trigger"] == "manual",
                };
                Step::Open
            }
            Self::Outside => Step::Outside,
            Self::Boundary { manual }
                if record["type"] == "user" && record["isCompactSummary"] == true =>
            {
                *self = Self::Summary { manual: *manual };
                Step::Inside
            }
            Self::Summary { .. } if idle_compaction_notice(record) => {
                *self = Self::Outside;
                Step::Closed
            }
            Self::Summary { manual: true }
                if text.starts_with("<local-command-caveat>")
                    && text.ends_with("</local-command-caveat>") =>
            {
                Step::Inside
            }
            Self::Summary { manual: true } if text.starts_with(COMPACT) => {
                *self = Self::Command {
                    prompt: record["promptId"].clone(),
                };
                Step::Inside
            }
            Self::Command { prompt }
                if compact_stdout(text)
                    && (prompt.is_null()
                        || record["promptId"].is_null()
                        || *prompt == record["promptId"]) =>
            {
                *self = Self::Quiet { after_mode: false };
                Step::ManualClosed
            }
            Self::Quiet { after_mode }
                if (*after_mode && record["type"] == "permission-mode")
                    || Self::bookkeeping(record) =>
            {
                *after_mode = record["type"] == "mode";
                Step::Quiet
            }
            Self::Boundary { .. } | Self::Summary { .. } | Self::Command { .. }
                if record["type"] != "user" && Self::bookkeeping(record) =>
            {
                Step::Inside
            }
            _ => {
                *self = Self::Outside;
                Step::Broken
            }
        }
    }
}

fn opens_turn(record: &Value) -> bool {
    if claude_sidechain_record(record) {
        return false;
    }
    match record["type"].as_str() {
        Some(
            "assistant" | "progress" | "result" | "permission-mode" | "api-request"
            | "api-request-blob" | "api-request-shape",
        )
        | None => true,
        Some("user") => record["isCompactSummary"] != true,
        Some("system") => matches!(
            record["subtype"].as_str(),
            Some(
                "compact_boundary"
                    | "scheduled_task_fire"
                    | "turn_duration"
                    | "stop_hook_summary"
                    | "init"
            )
        ),
        // Stop can publish additional context before the next user record arrives.
        Some("attachment") => {
            (record["attachment"]["type"] == "hook_success" && !idle_metadata(record))
                || (record["attachment"]["type"] == "hook_additional_context"
                    && record["attachment"]["hookEvent"] == "Stop")
        }
        Some(_) => false,
    }
}

/// Log an unlisted kind once per process, without its body.
fn note_unlisted(record: &Value) {
    if idle_metadata(record) {
        return;
    }
    static SEEN: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    let name = |at: &str| record.pointer(at).and_then(Value::as_str).unwrap_or("-");
    let kind = [name("/type"), name("/subtype"), name("/attachment/type")].join("/");
    if SEEN.lock().is_ok_and(|mut seen| seen.insert(kind.clone())) {
        tracing::info!(kind, "unlisted Claude transcript record");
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

/// The strict reply and reserved-command walks recognize these records as metadata.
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
            | "api-request-route"
            | "data-flow-incomplete"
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
            // Stop can persist added context before its next user record reaches the log.
            let continues = attachment["type"] == "hook_success"
                && attachment["hookEvent"] == "Stop"
                && attachment["stdout"]
                    .as_str()
                    .and_then(|stdout| serde_json::from_str::<Value>(stdout).ok())
                    .is_some_and(|output| {
                        output["hookSpecificOutput"]["hookEventName"] == "Stop"
                            && output["hookSpecificOutput"]["additionalContext"]
                                .as_str()
                                .is_some_and(|context| !context.is_empty())
                    });
            // Files and skills a compaction or resume re-attaches carry no turn of their own.
            !continues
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

/// For a writer that adds input to a running turn: past the markers Claude writes after each
/// prompt, a typed prompt or tool result is also still running. A reply with closing evidence
/// can prove Idle through the markers.
pub(super) fn observe_running(path: &Path) -> TuiTurnState {
    let Some((window, open, compacted)) = window(path, decides_running) else {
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
    // Completion before a compaction is still usable by the readiness proof with a live
    // composer check. The busy writer cannot delegate on that historical reply alone.
    if !open && !compacted && completed_reply_at_tail(path, &window, true) {
        return TuiTurnState::Idle;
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
    if super::completion_scan::claude_classifier_stopped(window) == Some(true) {
        return TuiTurnState::Idle;
    }
    observe_jsonl_window_turn_state(
        window,
        classify,
        classify_partial,
        MalformedJsonlLinePolicy::FallbackToPrevious,
        false,
    )
}

pub(crate) fn recent_background_activity(path: &Path, session: &str) -> bool {
    let mut initial_window = true;
    tool_open::widen(path, MAX_DECIDING_TAIL_BYTES, |window| {
        if std::mem::take(&mut initial_window)
            && window.lines.iter().rev().any(|line| {
                serde_json::from_str::<Value>(line).is_ok_and(|record| {
                    claude_sidechain_record(&record)
                        || record["toolUseResult"]["status"] == "async_launched"
                })
            })
        {
            return Some(true);
        }
        monitor_launched_in_parent(&window, session)
    })
    .unwrap_or(false)
}

fn monitor_launched_in_parent(window: &JsonlTailWindow, session: &str) -> Option<bool> {
    let mut closing_tail = true;
    let mut launches = BTreeSet::new();
    for line in window
        .lines
        .iter()
        .rev()
        .filter(|line| !line.trim().is_empty())
    {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            return Some(false);
        };
        if claude_sidechain_record(&record) {
            continue;
        }
        let native = record["sessionId"]
            .as_str()
            .or_else(|| record["session_id"].as_str());
        if native.is_some_and(|id| id != session) {
            return Some(false);
        }
        if reply_close_metadata(&record) || record["type"] == "result" {
            if !closing_tail {
                return Some(false);
            }
            continue;
        }
        let content = record.pointer("/message/content").and_then(Value::as_array);
        match record["type"].as_str() {
            Some("assistant") => {
                if completed_reply(&record) && !closing_tail {
                    return Some(false);
                }
                closing_tail = false;
                if native == Some(session)
                    && content.into_iter().flatten().any(|block| {
                        block["type"] == "tool_use"
                            && block["name"] == "Monitor"
                            && block["id"].as_str().is_some_and(|id| launches.contains(id))
                    })
                {
                    return Some(true);
                }
            }
            Some("user") => {
                let Some(blocks) = content.filter(|blocks| {
                    !blocks.is_empty() && blocks.iter().all(|block| block["type"] == "tool_result")
                }) else {
                    return Some(false);
                };
                closing_tail = false;
                if native == Some(session)
                    && let [result] = blocks.as_slice()
                    && let Some(id) = monitor_launch_id(&record["toolUseResult"], result)
                {
                    launches.insert(id.to_owned());
                }
            }
            Some("system")
                if matches!(
                    record["subtype"].as_str(),
                    Some("compact_boundary" | "init" | "scheduled_task_fire")
                ) =>
            {
                return Some(false);
            }
            _ => {}
        }
    }
    window.window_covers_file.then_some(false)
}

fn monitor_launch_id<'a>(launch: &Value, result: &'a Value) -> Option<&'a str> {
    if result["is_error"].as_bool().unwrap_or(false)
        || launch["taskId"].as_str().is_none_or(str::is_empty)
        || launch["timeoutMs"].as_u64().is_none()
        || launch["persistent"].as_bool().is_none()
    {
        return None;
    }
    result["tool_use_id"].as_str().filter(|id| !id.is_empty())
}

fn native_notification(record: &Value) -> bool {
    record["type"] == "user"
        && record["isMeta"] == true
        && record["origin"]["kind"] == "task-notification"
}

/// A root notification prompt owns the current turn until a terminal or a new prompt.
pub fn native_notification_turn_open(path: &Path) -> bool {
    if crate::services::claude::herdr_unanswered_stop::settled_end(path).is_some() {
        return false;
    }
    tool_open::widen(path, MAX_DECIDING_TAIL_BYTES, |window| {
        for record in window
            .lines
            .iter()
            .rev()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        {
            if claude_sidechain_record(&record) {
                continue;
            }
            if completed_reply(&record)
                || claude_envelope_turn_state(&record) == Some(TuiTurnState::Idle)
            {
                return Some(false);
            }
            if native_notification(&record) {
                return Some(true);
            }
            if record["type"] == "user"
                && record["isMeta"] != true
                && !record
                    .pointer("/message/content")
                    .and_then(Value::as_array)
                    .is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "tool_result"))
            {
                return Some(false);
            }
        }
        window.window_covers_file.then_some(false)
    })
    .unwrap_or(false)
}

/// Skips session markers without hiding a tool request or an autonomous native prompt.
fn past_marker_envelope(json: &Value) -> Option<TuiTurnState> {
    match claude_envelope_turn_state(json)? {
        TuiTurnState::Unknown => None,
        TuiTurnState::UserSubmitted if native_notification(json) => {
            Some(TuiTurnState::UserSubmitted)
        }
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
