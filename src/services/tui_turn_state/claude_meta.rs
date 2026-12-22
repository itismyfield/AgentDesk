//! Claude's standard transcript walk can reach a completed reply or running tool beneath session
//! markers. A busy writer's walk also reaches a prompt or tool result still owed a reply.
use super::*;
use crate::services::agent_protocol::claude_record::{ClaudeKind as Kind, ClaudeRecord};
use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;

pub(super) fn observe(path: &Path) -> TuiTurnState {
    observe_tail(path, false)
}

pub(super) fn observe_running(path: &Path) -> TuiTurnState {
    observe_tail(path, true)
}

pub(crate) fn claude_idle_without_marker(path: &Path) -> bool {
    crate::services::claude::herdr_unanswered_stop::or_idle(path, |path| {
        window(path, decides_running)
            .map(|(window, open, _)| direct_state(&window, open))
            .unwrap_or(TuiTurnState::Unknown)
    }) == TuiTurnState::Idle
}

fn direct_state(window: &JsonlTailWindow, open: bool) -> TuiTurnState {
    match walk(window, |row| row.turn_state(), partial_turn_state) {
        TuiTurnState::Idle if open => TuiTurnState::Unknown,
        state => state,
    }
}

fn observe_tail(path: &Path, running: bool) -> TuiTurnState {
    let Some((window, open, compacted)) =
        window(path, if running { decides_running } else { decides })
    else {
        return TuiTurnState::Unknown;
    };
    let state = direct_state(&window, open);
    if state == TuiTurnState::Idle || (running && state.is_busy()) {
        return state;
    }
    if !(open || running && compacted) && completed_tail_at_path(path, &window, running) {
        return TuiTurnState::Idle;
    }
    if state.is_busy() {
        return state;
    }
    match walk(&window, |row| row.past_marker(running), past_marker_partial) {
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
                .map(ClaudeRecord::new)
                .find(|row| {
                    !row.sidechain
                        && (matches!(row.kind, Kind::User | Kind::CompactBoundary)
                            || row
                                .turn_state()
                                .is_some_and(|state| state != TuiTurnState::Unknown))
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
            if let Some(work) = complete
                .iter()
                .map(ClaudeRecord::new)
                .zip(&closed)
                .rposition(|(row, skip)| !skip && row.opens_turn() && row.turn_state().is_none())
            {
                scan.floor = scan.floor.max(work);
            }
            let mut ids = complete
                .iter()
                .map(ClaudeRecord::new)
                .filter_map(ClaudeRecord::session_id);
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
        |row| row.turn_state().and(Some(TuiTurnState::Streaming)),
        |line| partial_turn_state(line).and(Some(TuiTurnState::Streaming)),
    );
    state != TuiTurnState::Unknown
}

/// As `decides` for the busy writer, whose walk past the markers can only answer busy.
fn decides_running(window: &JsonlTailWindow) -> bool {
    let state = walk(
        window,
        |row| row.past_marker(true).and(Some(TuiTurnState::Streaming)),
        |line| past_marker_partial(line).and(Some(TuiTurnState::Streaming)),
    );
    state != TuiTurnState::Unknown
}

fn completed_tail_at_path(path: &Path, window: &JsonlTailWindow, require_close: bool) -> bool {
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
    let mut permission_marker = false;
    for line in window
        .lines
        .iter()
        .rev()
        .filter(|line| !line.trim().is_empty())
    {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            return Some(false);
        };
        let row = ClaudeRecord::new(&record);
        if row.sidechain {
            continue;
        }
        let confirmed = row.confirmed_terminal();
        let Some(identified) = row.record_session(&mut native) else {
            return Some(false);
        };
        if permission_marker && !closed && confirmed && identified {
            return Some(true);
        }
        permission_marker |= row.kind == Kind::PermissionMode && identified;
        if row.completed_reply() {
            return Some(metadata && (close_confirmed || (!require_close && !closed)));
        }
        let closing = row.kind.reply_close();
        if !closing && !row.idle_metadata() {
            if !row.opens_turn() {
                row.note_unlisted();
            }
            return Some(false);
        }
        metadata = true;
        closed |= closing;
        close_confirmed |= confirmed;
    }
    window.window_covers_file.then_some(false)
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
    for (index, row) in records.iter().map(ClaudeRecord::new).enumerate() {
        match compaction.step(row) {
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
            CompactionStep::Quiet => closed[index] = row.kind != Kind::PermissionMode,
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
    pub(crate) fn fragment(row: ClaudeRecord<'_>) -> bool {
        let text = row.user_text();
        row.kind == Kind::User
            && (row.compact_summary
                || text.starts_with(COMPACT)
                || text.starts_with("<local-command-caveat>")
                || compact_stdout(text))
    }

    /// Unknown bookkeeping can preserve an existing end, but cannot supply one.
    pub(crate) fn bookkeeping(row: ClaudeRecord<'_>) -> bool {
        if row.opens_turn() {
            return false;
        }
        row.note_unlisted();
        true
    }

    pub(crate) fn step(&mut self, row: ClaudeRecord<'_>) -> CompactionStep {
        use CompactionStep as Step;
        if row.sidechain {
            return Step::Outside;
        }
        let text = row.user_text();
        match self {
            Self::Outside | Self::Quiet { .. } if row.kind == Kind::CompactBoundary => {
                *self = Self::Boundary {
                    manual: row.raw["compactMetadata"]["trigger"] == "manual",
                };
                Step::Open
            }
            Self::Outside => Step::Outside,
            Self::Boundary { manual } if row.kind == Kind::User && row.compact_summary => {
                *self = Self::Summary { manual: *manual };
                Step::Inside
            }
            Self::Summary { .. } if row.idle_compaction_notice() => {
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
                    prompt: row.raw["promptId"].clone(),
                };
                Step::Inside
            }
            Self::Command { prompt }
                if compact_stdout(text)
                    && (prompt.is_null()
                        || row.raw["promptId"].is_null()
                        || *prompt == row.raw["promptId"]) =>
            {
                *self = Self::Quiet { after_mode: false };
                Step::ManualClosed
            }
            Self::Quiet { after_mode }
                if (*after_mode && row.kind == Kind::PermissionMode) || Self::bookkeeping(row) =>
            {
                *after_mode = row.kind == Kind::Mode;
                Step::Quiet
            }
            Self::Boundary { .. } | Self::Summary { .. } | Self::Command { .. }
                if row.kind != Kind::User && Self::bookkeeping(row) =>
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

impl Kind {
    pub(crate) fn reply_close(self) -> bool {
        matches!(self, Self::TurnDuration | Self::StopSummary)
    }

    fn turn_state(self, interrupted: bool) -> Option<TuiTurnState> {
        use TuiTurnState::*;
        Some(match self {
            Self::Result | Self::TurnDuration | Self::StopSummary | Self::Init => Idle,
            Self::Assistant => Streaming,
            Self::User if interrupted => Idle,
            Self::User | Self::ScheduledFire => UserSubmitted,
            Self::PermissionMode => Unknown,
            _ => return None,
        })
    }
}

pub(crate) fn claude_interrupt_text(text: &str) -> bool {
    matches!(
        text,
        "[Request interrupted by user]" | "[Request interrupted by user for tool use]"
    )
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ClaudeRefusalPrompts {
    prompts: HashMap<String, Option<String>>,
    paired_session: Option<Option<String>>,
    stopped: bool,
}

impl ClaudeRefusalPrompts {
    pub(crate) fn stopped(&self) -> bool {
        self.stopped
    }

    pub(crate) fn has_prompt(&self) -> bool {
        !self.prompts.is_empty()
    }

    #[cfg(unix)]
    pub(crate) fn paired(&self) -> bool {
        self.paired_session.is_some()
    }

    pub(crate) fn observe_legacy(
        &mut self,
        row: ClaudeRecord<'_>,
        session: Option<&str>,
    ) -> Option<String> {
        self.paired_session = None;
        self.stopped = false;
        if let Some(prompt) = row.prompt_id() {
            self.prompts.clear();
            self.prompts
                .insert(prompt.into(), row.session_id().map(str::to_owned));
            None
        } else if let Some(target) = row.classifier_target(session) {
            self.prompts.remove_entry(target).map(|(id, _)| id)
        } else {
            None
        }
    }

    pub(crate) fn observe(&mut self, row: ClaudeRecord<'_>) -> Option<String> {
        if row.sidechain {
            return None;
        }
        if row.turn_end() {
            *self = Self::default();
        } else if let Some(prompt) = row.prompt_id() {
            if !self.prompts.contains_key(prompt) {
                self.prompts
                    .insert(prompt.into(), row.session_id().map(str::to_owned));
            }
            self.paired_session = None;
            self.stopped = false;
        } else if let Some(target) = row.classifier_target(None) {
            self.paired_session = Some(row.session_id().map(str::to_owned));
            if self.prompts.get(target).is_some_and(|session| {
                row.classifier_target_for_prompt(Some(target), session.as_deref())
                    .is_some()
            }) {
                let target = self.prompts.remove_entry(target).map(|(id, _)| id);
                self.stopped = self.prompts.is_empty();
                return target;
            }
        } else if row.is_api_refusal() {
            let paired = self.paired_session.as_ref().is_some_and(|prior| {
                prior
                    .as_deref()
                    .zip(row.session_id())
                    .is_none_or(|(a, b)| a == b)
            });
            if !paired
                && self.prompts.len() == 1
                && self.prompts.iter().next().is_some_and(|(prompt, session)| {
                    row.classifier_target_for_prompt(Some(prompt), session.as_deref())
                        .is_some()
                })
            {
                self.paired_session = Some(row.session_id().map(str::to_owned));
                self.stopped = true;
                return self.prompts.drain().next().map(|(id, _)| id);
            }
        } else if row.root_output() && row.raw["isApiErrorMessage"] != true {
            self.paired_session = None;
            self.stopped = false;
        }
        None
    }
}

impl<'a> ClaudeRecord<'a> {
    fn interrupted(self) -> bool {
        self.kind == Kind::User
            && self
                .content
                .as_str()
                .or_else(|| match self.blocks() {
                    [block] if block["type"] == "text" => block["text"].as_str(),
                    _ => None,
                })
                .is_some_and(|text| claude_interrupt_text(text.trim()))
    }

    pub(crate) fn root_prompt(self) -> bool {
        self.kind == Kind::User
            && !self.sidechain
            && !self.meta
            && !self.compact_summary
            && !self.interrupted()
            && (self
                .content
                .as_str()
                .is_some_and(|text| !text.trim().is_empty())
                || (self.blocks_of("text").next().is_some()
                    && self.blocks_of("tool_result").next().is_none()))
    }

    pub(crate) fn root_output(self) -> bool {
        !self.sidechain
            && !self.is_api_refusal()
            && matches!(self.kind, Kind::Assistant | Kind::Result)
    }

    pub(crate) fn classifier_target(self, session: Option<&str>) -> Option<&'a str> {
        if self.kind != Kind::Refusal
            || self.sidechain
            || session
                .zip(self.raw["sessionId"].as_str())
                .is_some_and(|(a, b)| a != b)
        {
            return None;
        }
        self.raw["refusedUserMessageUuid"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
    }

    pub(crate) fn classifier_target_for_prompt<'p>(
        self,
        active_prompt: Option<&'p str>,
        session: Option<&str>,
    ) -> Option<&'p str> {
        active_prompt.filter(|prompt| {
            self.classifier_target(session) == Some(*prompt)
                || (self.is_api_refusal()
                    && session.zip(self.session_id()).is_none_or(|(a, b)| a == b))
        })
    }

    pub(crate) fn prompt_id(self) -> Option<&'a str> {
        self.root_prompt()
            .then(|| self.raw["uuid"].as_str())
            .flatten()
            .filter(|id| !id.trim().is_empty())
    }

    pub(super) fn turn_state(self) -> Option<TuiTurnState> {
        if self.sidechain || self.is_api_refusal() {
            return None;
        }
        self.kind.turn_state(self.interrupted())
    }

    pub(crate) fn turn_end(self) -> bool {
        self.kind == Kind::Result || self.kind.reply_close() || self.interrupted()
    }

    pub(crate) fn record_session(self, native: &mut Option<String>) -> Option<bool> {
        let Some(id) = self.session_id() else {
            return Some(false);
        };
        (native.get_or_insert_with(|| id.to_owned()).as_str() == id).then_some(!id.is_empty())
    }

    pub(crate) fn confirmed_terminal(self) -> bool {
        (self.kind == Kind::TurnDuration && self.raw["durationMs"].as_u64().is_some())
            || self.quiet_stop_summary().is_some()
    }

    pub(crate) fn quiet_stop_summary(self) -> Option<&'a str> {
        let empty = |key: &str| self.raw[key].as_array().is_some_and(Vec::is_empty);
        (self.kind == Kind::StopSummary
            && self.raw["preventedContinuation"] == false
            && empty("hookErrors")
            && (self.raw["hookAdditionalContext"].is_null() || empty("hookAdditionalContext"))
            && (self.raw["stopReason"].is_null() || self.raw["stopReason"] == ""))
            .then(|| self.raw["toolUseID"].as_str())
            .flatten()
            .filter(|id| !id.is_empty())
    }

    fn user_text(self) -> &'a str {
        if self.kind == Kind::User {
            self.content.as_str().unwrap_or("").trim()
        } else {
            ""
        }
    }

    fn idle_compaction_notice(self) -> bool {
        self.kind == Kind::Informational
            && self.raw["content"]
                .as_str()
                .is_some_and(|content| content.contains("\"idleCompaction\""))
    }

    fn opens_turn(self) -> bool {
        if self.sidechain || self.is_api_refusal() {
            return false;
        }
        use Kind::*;
        match self.kind {
            Assistant | Progress | Result | PermissionMode | ApiRequest | Missing
            | CompactBoundary | ScheduledFire | TurnDuration | StopSummary | Init => true,
            User => !self.compact_summary,
            Attachment => {
                let attachment = &self.raw["attachment"];
                match attachment["type"].as_str() {
                    Some("hook_success") => stop_adds_context(attachment),
                    Some("hook_additional_context") => attachment["hookEvent"] == "Stop",
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn note_unlisted(self) {
        if self.idle_metadata() {
            return;
        }
        static SEEN: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
        let name = |at: &str| self.raw.pointer(at).and_then(Value::as_str).unwrap_or("-");
        let kind = [name("/type"), name("/subtype"), name("/attachment/type")].join("/");
        if SEEN.lock().is_ok_and(|mut seen| seen.insert(kind.clone())) {
            tracing::info!(kind, "unlisted Claude transcript record");
        }
    }

    pub(crate) fn completed_reply(self) -> bool {
        self.kind == Kind::Assistant
            && self.message["stop_reason"] == "end_turn"
            && !self.requests_tool()
    }

    pub(crate) fn idle_metadata(self) -> bool {
        use Kind::*;
        match self.kind {
            FileHistory | LastPrompt | QueueOperation | Mode | PermissionMode | Metadata
            | Informational => true,
            Attachment => {
                let attachment = &self.raw["attachment"];
                match attachment["type"].as_str() {
                    Some("hook_success") => !stop_adds_context(attachment),
                    Some(
                        "agent_listing_delta"
                        | "skill_listing"
                        | "mcp_instructions_delta"
                        | "environment"
                        | "model"
                        | "language"
                        | "todo_reminder"
                        | "queued_command"
                        | "file"
                        | "compact_file_reference"
                        | "invoked_skills",
                    ) => true,
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn native_notification(self) -> bool {
        self.kind == Kind::User && self.meta && self.raw["origin"]["kind"] == "task-notification"
    }

    fn requests_tool(self) -> bool {
        self.blocks_of("tool_use").next().is_some()
    }

    fn past_marker(self, running: bool) -> Option<TuiTurnState> {
        use TuiTurnState::*;
        match self.turn_state()? {
            Unknown => None,
            Streaming if self.requests_tool() => Some(Streaming),
            UserSubmitted
                if self.native_notification()
                    || (running
                        && !self.meta
                        && !self.compact_summary
                        && !self.content.as_str().is_some_and(|text| {
                            text.starts_with("<local-command-") || text.starts_with("<command-")
                        })) =>
            {
                Some(UserSubmitted)
            }
            _ => Some(Unknown),
        }
    }
}

fn stop_adds_context(attachment: &Value) -> bool {
    attachment["hookEvent"] == "Stop"
        && attachment["stdout"]
            .as_str()
            .and_then(|stdout| serde_json::from_str::<Value>(stdout).ok())
            .is_some_and(|output| {
                let hook = &output["hookSpecificOutput"];
                hook["hookEventName"] == "Stop"
                    && hook["additionalContext"]
                        .as_str()
                        .is_some_and(|context| !context.is_empty())
            })
}

fn partial_turn_state(line: &str) -> Option<TuiTurnState> {
    if !line.trim_start().starts_with('{') {
        return None;
    }
    let kind = top_level_string_field_fragment(line, "type")?;
    let subtype = (kind == "system")
        .then(|| top_level_string_field_fragment(line, "subtype"))
        .flatten();
    Kind::classify(Some(&kind), subtype.as_deref()).turn_state(false)
}

fn walk(
    window: &JsonlTailWindow,
    classify: impl Fn(ClaudeRecord<'_>) -> Option<TuiTurnState>,
    classify_partial: fn(&str) -> Option<TuiTurnState>,
) -> TuiTurnState {
    if super::completion_scan::claude_classifier_stopped(window) == Some(true) {
        return TuiTurnState::Idle;
    }
    observe_jsonl_window_turn_state(
        window,
        |json| classify(ClaudeRecord::new(json)),
        classify_partial,
        MalformedJsonlLinePolicy::FallbackToPrevious,
        false,
    )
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
            let row = ClaudeRecord::new(&record);
            if row.sidechain {
                continue;
            }
            if row.completed_reply() || row.turn_state() == Some(TuiTurnState::Idle) {
                return Some(false);
            }
            if row.native_notification() {
                return Some(true);
            }
            if row.kind == Kind::User && !row.meta && row.blocks_of("tool_result").next().is_none()
            {
                return Some(false);
            }
        }
        window.window_covers_file.then_some(false)
    })
    .unwrap_or(false)
}

/// A torn line cannot show a tool call, so past the markers it only ends the walk.
fn past_marker_partial(line: &str) -> Option<TuiTurnState> {
    (partial_turn_state(line)? != TuiTurnState::Unknown).then_some(TuiTurnState::Unknown)
}

#[cfg(test)]
#[path = "claude_meta_tests.rs"]
mod tests;
