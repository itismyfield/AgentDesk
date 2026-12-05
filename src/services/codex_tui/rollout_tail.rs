mod discovery;
mod handoff;
mod options;
#[cfg(test)]
pub(crate) use discovery::find_rollout_by_session_id_under;
pub use discovery::{default_codex_home, observe_rollout_turn_state, rollout_file_matches_cwd};
pub use discovery::{default_codex_sessions_dir, find_rollout_by_session_id};
use discovery::{latest_rollout_for_cwd_and_session_since, rollout_file_len, same_path};
use handoff::{
    discord_handoff_tail_options, pane_busy_probe_for_tmux,
    tail_latest_rollout_for_cwd_with_handoff_options,
};
#[cfg(test)]
use options::DEFAULT_PANE_BUSY_VETO_CAP_SECS;

#[cfg(test)]
use serde_json::Value;
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant, SystemTime};

use crate::services::agent_protocol::StreamMessage;
use crate::services::platform::tmux::PaneLiveness;
use crate::services::provider::{CancelToken, ReadOutputResult, cancel_requested};
use crate::services::session_host::legacy_collapse::ConfirmedDeadPane;
use parser::{
    RolloutParseState, emit_done, process_rollout_line_bytes,
    task_complete_fallback_supersedes_final_text,
};
pub use parser::{RolloutRecordDecoder, recover_captured_rollout_response};
// REQ-006: share the single rollout discovery primitive so `session.rs` and
// `rollout_tail.rs` do not maintain two divergent directory walkers. Tailing
// semantics are unchanged — callers here still apply their own cwd/session/mtime
// filters after discovery.
use super::rollout_index::rollout_files_under;

mod legacy_selection;
mod parser;
pub(crate) mod provenance;

pub use legacy_selection::{latest_rollout_for_cwd_since, latest_unclaimed_rollout_for_cwd_since};
use legacy_selection::{wait_for_latest_rollout_for_cwd, wait_for_resumed_rollout_for_session};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolloutTailOutcome {
    pub rollout_path: PathBuf,
    pub harvest: crate::services::session_backend::ReadHarvestStats,
    pub lines_read: usize,
    pub bytes_read: u64,
    pub final_offset: u64,
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexTuiTailResult {
    pub read_result: ReadOutputResult,
    pub rollout_path: PathBuf,
    pub final_offset: u64,
    pub session_id: Option<String>,
}

pub struct RolloutTailOptions {
    pub wait_for_rollout: Duration,
    pub terminal_drain: Duration,
    /// Maximum time the tailer waits at EOF for the assistant text to begin
    /// streaming. `None` disables the deadline (used by `replay_rollout_file`).
    pub assistant_response_deadline: Option<Duration>,
    /// #2419 follow-up: bounded recovery deadline for a pending tool call
    /// that never resolves (hung tool / malformed line / call_id skew).
    /// Measured as inactivity since the last lifecycle event. `None`
    /// disables the deadline; used by `replay_rollout_file` and by tests
    /// that want the legacy unbounded behaviour.
    pub pending_tool_call_deadline: Option<Duration>,
    /// #2423: when `true` (default), the tail loop interprets an explicit
    /// `event_msg/task_complete` rollout entry — combined with a zero
    /// outstanding tool-call balance — as an immediate `Done` signal,
    /// bypassing `terminal_drain`. Set to `false` to force the legacy
    /// drain-only behaviour as an emergency runtime escape hatch.
    pub enable_task_complete_fast_path: bool,
    /// #2453: extended drain budget applied when the tail observes ZERO
    /// `event_msg` records during the turn (legacy Codex CLI fingerprint).
    /// Modern CLIs emit at least one `event_msg` (typically `token_count`)
    /// per message, so this branch only activates against legacy/unknown
    /// rollout writers. Setting this to `terminal_drain` (or `None`)
    /// restores the pre-#2453 behaviour where a single uniform drain
    /// governs every variant.
    pub legacy_terminal_drain: Option<Duration>,
    /// #2429 (HIGH 2 follow-up): also enforce the pending-tool-call deadline
    /// when no assistant text has been observed yet. Previously the
    /// recovery branch was guarded on `state.saw_assistant_text`, which
    /// meant a tool-first stuck call could pin the turn until the global
    /// `assistant_response_deadline` (30 min). Defaults to `true` so a
    /// tool-only hang surfaces inside the bounded pending-tool budget.
    pub apply_pending_tool_deadline_without_assistant_text: bool,
    /// Optional tmux session owner used to classify rollout user messages as
    /// SSH-direct input versus Discord-routed duplicates.
    pub tmux_session_name: Option<String>,
    /// Discord-origin prompt that launched this Codex TUI turn. Initial
    /// launch/resume can take longer than the short global pending TTL, so
    /// the tail keeps a turn-local copy until the matching rollout user
    /// message is observed.
    pub discord_origin_prompt: Option<String>,
    /// Optional pane-busy probe. Only `Fresh` vetoes the pending-tool recovery
    /// Done; idle, expired, and unavailable evidence preserve the legacy
    /// fail-open completion behavior.
    pub pane_busy_probe: Option<Box<dyn FnMut() -> super::input::CodexPaneBusySignal + Send>>,
    /// Hard wall-clock cap for the continuous `Fresh` veto interval after the
    /// pending-tool deadline. Once reached, recovery fails open to `Done`.
    pub pane_busy_veto_cap: Duration,
    terminal_range_eligible: bool,
    /// The Codex native turn a direct input's tail answers; its reply ends with that turn.
    own_turn: Option<String>,
    launch_context: Option<crate::services::tui_prompt_dedupe::binding_context::BindingContext>,
}

pub fn tail_latest_rollout_for_cwd_with_handoff_for_tmux<L: Into<PaneLiveness>>(
    cwd: &Path,
    modified_since: SystemTime,
    sender: Sender<StreamMessage>,
    cancel_token: Option<Arc<CancelToken>>,
    is_alive: impl FnMut() -> L,
    tmux_session_name: &str,
    discord_origin_prompt: Option<&str>,
) -> Result<CodexTuiTailResult, String> {
    let options = discord_handoff_tail_options(tmux_session_name, discord_origin_prompt);
    tail_latest_rollout_for_cwd_with_handoff_options(
        cwd,
        modified_since,
        sender,
        cancel_token,
        is_alive,
        options,
    )
}

/// The launch retains its pinned sessions root until discovery and source publication finish.
pub(crate) fn tail_fresh_launch<L: Into<PaneLiveness>>(
    context: &crate::services::tui_prompt_dedupe::binding_context::BindingContext,
    cwd: &Path,
    modified_since: SystemTime,
    sender: Sender<StreamMessage>,
    cancel_token: Option<Arc<CancelToken>>,
    is_alive: impl FnMut() -> L,
    prompt: &str,
) -> Result<CodexTuiTailResult, String> {
    let admitted = context.channel_id.is_some_and(|channel| {
        crate::services::tui_o::cutover::boot_snapshot()
            .and_then(|boot| boot.output_candidate(channel))
            .is_some_and(|candidate| {
                candidate.late_adopt_origin()
                    && matches!(
                        candidate.peek(),
                        crate::services::tui_o::channel_policy::Adoption::Pending
                            | crate::services::tui_o::channel_policy::Adoption::Deferred
                    )
                    && candidate.first_mark().is_some()
            })
    });
    if context.launch_mode != "fresh" || !admitted {
        return tail_latest_rollout_for_cwd_with_handoff_for_tmux(
            cwd,
            modified_since,
            sender,
            cancel_token,
            is_alive,
            &context.tmux_session,
            Some(prompt),
        );
    }
    let mut options = discord_handoff_tail_options(&context.tmux_session, Some(prompt));
    options.launch_context = Some(context.clone());
    tail_latest_rollout_for_cwd_with_handoff_options(
        cwd,
        modified_since,
        sender,
        cancel_token,
        is_alive,
        options,
    )
}

// #3034: test-only — pins the from-offset replay contract; production replays
// via `tail_rollout_file_from_offset` (which threads cancel/is-alive).
#[allow(dead_code)]
pub fn replay_rollout_file(
    rollout_path: &Path,
    start_offset: u64,
    sender: &Sender<StreamMessage>,
) -> Result<RolloutTailOutcome, String> {
    let (result, outcome) = tail_rollout_file_until_assistant_response(
        rollout_path,
        start_offset,
        None,
        sender,
        None,
        || false,
        Duration::ZERO,
        None,
        None,
        true,
        None,
        true,
        None,
        None,
    )?;
    match result {
        ReadOutputResult::Completed { .. } | ReadOutputResult::SessionDied { .. } => Ok(outcome),
        ReadOutputResult::Cancelled { .. } => Err("rollout replay cancelled".to_string()),
    }
}

pub fn tail_rollout_file_from_offset<L: Into<PaneLiveness>>(
    rollout_path: &Path,
    start_offset: u64,
    session_id: Option<&str>,
    sender: Sender<StreamMessage>,
    cancel_token: Option<Arc<CancelToken>>,
    is_alive: impl FnMut() -> L,
) -> Result<ReadOutputResult, String> {
    tail_rollout_file_from_offset_with_pane_busy_probe(
        rollout_path,
        start_offset,
        session_id,
        sender,
        cancel_token,
        is_alive,
        None,
        None,
    )
    .map(|result| result.0)
}

#[cfg(any(test, feature = "test-support"))]
pub fn tail_rollout_file_from_offset_for_tmux<L: Into<PaneLiveness>>(
    rollout_path: &Path,
    start_offset: u64,
    session_id: Option<&str>,
    sender: Sender<StreamMessage>,
    cancel_token: Option<Arc<CancelToken>>,
    is_alive: impl FnMut() -> L,
    tmux_session_name: &str,
) -> Result<ReadOutputResult, String> {
    tail_recovery_rollout_for_tmux(
        rollout_path,
        start_offset,
        session_id,
        sender,
        cancel_token,
        is_alive,
        tmux_session_name,
    )
    .map(|result| result.0)
}

pub use following_source::{
    FixedRecoverySource, tail_fixed_recovery_rollout, tail_recovery_rollout_for_tmux,
};

/// Strict idle reader completion carries the opened descriptor, never a later path stat.
pub fn tail_idle_rollout_for_tmux<L: Into<PaneLiveness>>(
    (rollout_path, start_offset): (&Path, u64),
    session_id: Option<String>,
    sender: Sender<StreamMessage>,
    cancel_token: Option<Arc<CancelToken>>,
    is_alive: impl FnMut() -> L,
    tmux_session_name: &str,
    own_turn: Option<String>,
) -> Result<(ReadOutputResult, RolloutTailOutcome), String> {
    let options = RolloutTailOptions {
        pane_busy_probe: Some(pane_busy_probe_for_tmux(tmux_session_name)),
        tmux_session_name: Some(tmux_session_name.to_owned()),
        own_turn,
        ..Default::default()
    };
    tail_rollout_file_until_assistant_response_with_pane_busy_probe(
        rollout_path,
        start_offset,
        session_id,
        &sender,
        cancel_token,
        is_alive,
        options,
    )
}

#[allow(clippy::too_many_arguments)]
fn tail_rollout_file_from_offset_with_pane_busy_probe<L: Into<PaneLiveness>>(
    rollout_path: &Path,
    start_offset: u64,
    session_id: Option<&str>,
    sender: Sender<StreamMessage>,
    cancel_token: Option<Arc<CancelToken>>,
    is_alive: impl FnMut() -> L,
    pane_busy_probe: Option<Box<dyn FnMut() -> super::input::CodexPaneBusySignal + Send>>,
    tmux_session_name: Option<&str>,
) -> Result<(ReadOutputResult, RolloutTailOutcome), String> {
    let mut defaults = RolloutTailOptions::default();
    defaults.pane_busy_probe = pane_busy_probe;
    defaults.tmux_session_name = tmux_session_name
        .filter(|_| super::verified_tail::is_verified(tmux_session_name))
        .map(str::to_owned);
    tail_rollout_file_until_assistant_response_with_pane_busy_probe(
        rollout_path,
        start_offset,
        session_id.map(ToString::to_string),
        &sender,
        cancel_token,
        is_alive,
        defaults,
    )
}

/// Tail exactly the rollout already bound to a live Codex TUI pane.
///
/// Unlike the cold resume path, warm follow-up never discovers or switches to
/// another rollout. Eligibility has already pinned `(path, session_id)`, and
/// the caller captures `start_offset` before prompt submission. Keeping the
/// Discord-origin prompt in the turn-local parser state preserves dedupe even
/// if the global pending ledger expires during a long response.
#[allow(clippy::too_many_arguments)]
pub fn tail_warm_followup_rollout_for_tmux<L: Into<PaneLiveness>>(
    rollout_path: &Path,
    start_offset: u64,
    session_id: &str,
    sender: Sender<StreamMessage>,
    cancel_token: Option<Arc<CancelToken>>,
    is_alive: impl FnMut() -> L,
    tmux_session_name: &str,
    discord_origin_prompt: &str,
) -> Result<CodexTuiTailResult, String> {
    persist_codex_tui_rollout_marker(
        Some(tmux_session_name),
        rollout_path,
        Some(session_id),
        Some(start_offset),
    );
    let options = discord_handoff_tail_options(tmux_session_name, Some(discord_origin_prompt));
    tail_rollout_file_until_assistant_response_with_pane_busy_probe(
        rollout_path,
        start_offset,
        Some(session_id.to_string()),
        &sender,
        cancel_token,
        is_alive,
        options,
    )
    .map(|(read_result, outcome)| CodexTuiTailResult {
        read_result,
        rollout_path: outcome.rollout_path,
        final_offset: outcome.final_offset,
        session_id: outcome.session_id,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn tail_resumed_rollout_for_session_with_handoff_for_tmux<L: Into<PaneLiveness>>(
    cwd: &Path,
    session_id: &str,
    previous_rollout_path: &Path,
    previous_start_offset: u64,
    modified_since: SystemTime,
    sender: Sender<StreamMessage>,
    cancel_token: Option<Arc<CancelToken>>,
    is_alive: impl FnMut() -> L,
    tmux_session_name: &str,
    discord_origin_prompt: Option<&str>,
) -> Result<CodexTuiTailResult, String> {
    if super::verified_tail::is_verified(Some(tmux_session_name)) {
        return tail_latest_rollout_for_cwd_with_handoff_options(
            cwd,
            modified_since,
            sender,
            cancel_token,
            is_alive,
            discord_handoff_tail_options(tmux_session_name, discord_origin_prompt),
        );
    }
    let sessions_dir = default_codex_sessions_dir()
        .ok_or_else(|| "Codex sessions directory is unavailable".to_string())?;
    // #5264 PR-B: this entry point was the one that left `terminal_range_eligible` at its
    // default, so resumed turns kept the duplicate-replay hazard this change closes for
    // fresh and warm ones. Its sole production caller passes `Some(prompt)`, as its two
    // siblings do.
    let options = discord_handoff_tail_options(tmux_session_name, discord_origin_prompt);
    tail_resumed_rollout_for_session_with_handoff_options(
        cwd,
        session_id,
        previous_rollout_path,
        previous_start_offset,
        modified_since,
        &sessions_dir,
        sender,
        cancel_token,
        is_alive,
        options,
    )
}

// #3034: test-only — the non-handoff resumed-tail variant is exercised by the
// resume regression tests; production uses the `_with_handoff_for_tmux` form.
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
fn tail_resumed_rollout_for_session_with_options<L: Into<PaneLiveness>>(
    cwd: &Path,
    session_id: &str,
    previous_rollout_path: &Path,
    previous_start_offset: u64,
    modified_since: SystemTime,
    sessions_dir: &Path,
    sender: Sender<StreamMessage>,
    cancel_token: Option<Arc<CancelToken>>,
    is_alive: impl FnMut() -> L,
    options: RolloutTailOptions,
) -> Result<ReadOutputResult, String> {
    tail_resumed_rollout_for_session_with_handoff_options(
        cwd,
        session_id,
        previous_rollout_path,
        previous_start_offset,
        modified_since,
        sessions_dir,
        sender,
        cancel_token,
        is_alive,
        options,
    )
    .map(|result| result.read_result)
}

#[allow(clippy::too_many_arguments)]
fn tail_resumed_rollout_for_session_with_handoff_options<L: Into<PaneLiveness>>(
    cwd: &Path,
    session_id: &str,
    previous_rollout_path: &Path,
    previous_start_offset: u64,
    modified_since: SystemTime,
    sessions_dir: &Path,
    sender: Sender<StreamMessage>,
    cancel_token: Option<Arc<CancelToken>>,
    mut is_alive: impl FnMut() -> L,
    options: RolloutTailOptions,
) -> Result<CodexTuiTailResult, String> {
    if super::verified_tail::is_verified(options.tmux_session_name.as_deref()) {
        return tail_latest_rollout_for_cwd_with_handoff_options(
            cwd,
            modified_since,
            sender,
            cancel_token,
            is_alive,
            options,
        );
    }
    let mut death = ConfirmedDeadPane::default();
    let mut startup =
        super::startup_dialog::StartupCheck::new(cwd, options.tmux_session_name.as_deref());
    let discovered = wait_for_resumed_rollout_for_session(
        cwd,
        session_id,
        previous_rollout_path,
        previous_start_offset,
        modified_since,
        sessions_dir,
        cancel_token.as_deref(),
        &mut || startup.alive(!death.observe(is_alive().into(), None)),
        options.wait_for_rollout,
    );
    let rollout_path = startup.finish(discovered, || {
        if rollout_file_len(previous_rollout_path).is_some_and(|len| len > previous_start_offset) {
            Some(previous_rollout_path.to_path_buf())
        } else {
            latest_rollout_for_cwd_and_session_since(cwd, session_id, modified_since, sessions_dir)
        }
    })?;
    let start_offset = if same_path(&rollout_path, previous_rollout_path) {
        previous_start_offset
    } else {
        0
    };
    persist_codex_tui_rollout_marker(
        options.tmux_session_name.as_deref(),
        &rollout_path,
        Some(session_id),
        Some(start_offset),
    );
    let known_session_id = (start_offset > 0).then(|| session_id.to_string());
    tail_rollout_file_until_assistant_response_with_pane_busy_probe(
        &rollout_path,
        start_offset,
        known_session_id,
        &sender,
        cancel_token,
        is_alive,
        options,
    )
    .map(|(read_result, outcome)| CodexTuiTailResult {
        read_result,
        rollout_path: outcome.rollout_path,
        final_offset: outcome.final_offset,
        session_id: outcome.session_id,
    })
}

fn persist_codex_tui_rollout_marker(
    tmux_session_name: Option<&str>,
    rollout_path: &Path,
    session_id: Option<&str>,
    rollout_start_offset: Option<u64>,
) {
    let Some(tmux_session_name) = tmux_session_name else {
        return;
    };
    if super::verified_tail::is_verified(Some(tmux_session_name)) {
        return;
    }
    if let Err(error) =
        crate::services::codex_tui::session::write_codex_tui_rollout_marker_with_start_offset(
            tmux_session_name,
            rollout_path,
            session_id,
            rollout_start_offset,
        )
    {
        tracing::warn!(
            tmux_session_name,
            rollout_path = %rollout_path.display(),
            error,
            "failed to persist Codex TUI rollout marker after transcript discovery"
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn tail_rollout_file_until_assistant_response<L: Into<PaneLiveness>>(
    rollout_path: &Path,
    start_offset: u64,
    initial_session_id: Option<String>,
    sender: &Sender<StreamMessage>,
    cancel_token: Option<Arc<CancelToken>>,
    is_alive: impl FnMut() -> L,
    terminal_drain: Duration,
    assistant_response_deadline: Option<Duration>,
    pending_tool_call_deadline: Option<Duration>,
    enable_task_complete_fast_path: bool,
    legacy_terminal_drain: Option<Duration>,
    apply_pending_tool_deadline_without_assistant_text: bool,
    tmux_session_name: Option<String>,
    discord_origin_prompt: Option<String>,
) -> Result<(ReadOutputResult, RolloutTailOutcome), String> {
    tail_rollout_file_until_assistant_response_with_pane_busy_probe(
        rollout_path,
        start_offset,
        initial_session_id,
        sender,
        cancel_token,
        is_alive,
        RolloutTailOptions {
            terminal_drain,
            assistant_response_deadline,
            pending_tool_call_deadline,
            enable_task_complete_fast_path,
            legacy_terminal_drain,
            apply_pending_tool_deadline_without_assistant_text,
            tmux_session_name,
            discord_origin_prompt,
            ..RolloutTailOptions::default()
        },
    )
}

mod following_source;
use following_source::tail_rollout_file_until_assistant_response_with_pane_busy_probe;

/// Relay suppression wrapper for `Sender<StreamMessage>` used by the Codex
/// TUI rollout tail.
///
/// Contract (see docs/codex-tui-cancel-boundary.md):
/// - Once the shared `CancelToken` is flipped to cancelled, every subsequent
///   `send` is dropped silently. There is no "drain the in-flight assistant
///   text first" carve-out: a cancel is a hard relay boundary.
/// - This is the single producer-side enforcement point. The bridge / watcher
///   consumers will also drain `rx` after cancel but the canonical guarantee
///   that no post-cancel `StreamMessage` is emitted lives here, in the only
///   thread that owns the rollout file.
/// - `cancel_observed()` is a snapshot of the shared flag and is used by the
///   read loop to decide whether to return `ReadOutputResult::Cancelled` —
///   it MUST remain consistent with the actual `send` suppression so a tail
///   that returned `Cancelled` is guaranteed to have stopped emitting.
struct RelaySuppressionSender<'a> {
    inner: &'a Sender<StreamMessage>,
    cancel_token: Option<&'a CancelToken>,
    source_pin: Option<super::verified_tail::SourcePin>,
    source_identity: crate::services::cluster::stream_relay::SourceFileIdentity,
}

impl<'a> RelaySuppressionSender<'a> {
    fn new(inner: &'a Sender<StreamMessage>, cancel_token: Option<&'a CancelToken>) -> Self {
        Self {
            inner,
            cancel_token,
            source_pin: None,
            source_identity:
                crate::services::cluster::stream_relay::SourceFileIdentity::Unavailable,
        }
    }

    fn cancel_observed(&self) -> bool {
        cancel_requested(self.cancel_token)
    }

    fn send(&self, message: StreamMessage) {
        if self
            .source_pin
            .as_ref()
            .is_some_and(|pin| !pin.wait(self.cancel_token, self.source_identity))
        {
            return;
        }
        if self.cancel_observed() {
            // Post-cancel relay suppression. Dropping the message here is
            // intentional: the cancelled turn must not emit any further
            // StreamMessage so the bridge does not relay it to Discord or
            // mutate inflight state on its behalf.
            return;
        }
        let _ = self.inner.send(message);
    }
}

fn try_process_complete_partial_line(
    partial: &mut Vec<u8>,
    sender: &RelaySuppressionSender<'_>,
    state: &mut RolloutParseState,
    accept: &parser::RecordAcceptance<'_>,
) -> bool {
    if !partial.ends_with(b"\n")
        || accept.accept_next_record(state) == parser::NextRecord::StopBefore
    {
        return false;
    }
    let line = std::mem::take(partial);
    state.record(line.len());
    process_rollout_line_bytes(&line, sender, state)
}

/// The durable cursor ends after the last accepted newline, including on recovery joins.
fn outcome(state: &RolloutParseState, source_start: u64, path: &Path) -> RolloutTailOutcome {
    RolloutTailOutcome {
        rollout_path: path.to_path_buf(),
        harvest: state.harvest,
        lines_read: state.lines_read,
        bytes_read: state.bytes_read,
        final_offset: source_start.saturating_add(state.bytes_read),
        session_id: state.session_id.clone(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RolloutFinalizePath {
    Hook,
    Envelope,
    Heuristic,
}

impl RolloutFinalizePath {
    fn as_str(self) -> &'static str {
        match self {
            Self::Hook => "hook",
            Self::Envelope => "envelope",
            Self::Heuristic => "heuristic",
        }
    }
}

fn observe_codex_completion_hooks(
    hook_events: &mut tokio::sync::broadcast::Receiver<
        crate::services::claude_tui::hook_server::HookEvent,
    >,
    state: &mut RolloutParseState,
) {
    loop {
        match hook_events.try_recv() {
            Ok(event) => {
                if codex_completion_hook_matches(&event, state) {
                    state.hook_completion_seen = true;
                    state.lifecycle_activity = true;
                    tracing::debug!(
                        session_id = %event.session_id,
                        event = event.kind.as_str(),
                        "codex rollout tail observed completion hook"
                    );
                }
            }
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(skipped)) => {
                tracing::warn!(
                    skipped,
                    "codex rollout tail lagged while reading hook completion events"
                );
            }
            Err(tokio::sync::broadcast::error::TryRecvError::Closed) => break,
        }
    }
}

fn codex_completion_hook_matches(
    event: &crate::services::claude_tui::hook_server::HookEvent,
    state: &RolloutParseState,
) -> bool {
    if event.provider != "codex" {
        return false;
    }
    if !matches!(
        event.kind,
        crate::services::claude_tui::hook_server::HookEventKind::Stop
            | crate::services::claude_tui::hook_server::HookEventKind::SubagentStop
    ) {
        return false;
    }
    state
        .session_id
        .as_deref()
        .is_some_and(|session_id| session_id == event.session_id)
        || state
            .tmux_session_name
            .as_deref()
            .is_some_and(|tmux_session_name| tmux_session_name == event.session_id)
}

fn explicit_finalize_path(
    state: &mut RolloutParseState,
    enable_task_complete_fast_path: bool,
) -> Option<RolloutFinalizePath> {
    if state.has_pending_tool_call() {
        return None;
    }

    // The Stop hook can beat the turn's `task_complete` record; a writer that emits event records
    // ends only after reading it, so the reader's range covers the decoded terminal.
    if state.hook_completion_seen
        && state.saw_assistant_text
        && (state.turn_complete_seen || !state.seen_any_event_msg)
    {
        return Some(RolloutFinalizePath::Hook);
    }

    let envelope_completion_seen = state.explicit_composer_ready_seen
        || (enable_task_complete_fast_path && state.synthetic_composer_ready_seen);
    if !envelope_completion_seen {
        return None;
    }

    promote_task_complete_fallback_text(state);

    // A bodyless terminal needs the managed input's own native completion witness.
    if !parser::managed_empty::body_or_verified_empty(state) {
        if !state.explicit_completion_missing_text_warned {
            tracing::warn!(
                hook_completion_seen = state.hook_completion_seen,
                explicit_composer_ready_seen = state.explicit_composer_ready_seen,
                synthetic_composer_ready_seen = state.synthetic_composer_ready_seen,
                "codex rollout explicit completion signal missing assistant text; falling back to drain"
            );
            state.explicit_completion_missing_text_warned = true;
        }
        return None;
    }

    Some(RolloutFinalizePath::Envelope)
}

fn promote_task_complete_fallback_text(state: &mut RolloutParseState) {
    let Some(text) = state.task_complete_fallback_text.take() else {
        return;
    };
    let had_streamed_text = state.saw_assistant_text;

    // Always consume the authoritative body: replace what it supersedes (whole
    // text or last message), drop a proven mirror, append anything else.
    let superseded_from = [0, state.last_message_start].into_iter().find(|&start| {
        state
            .final_text
            .get(start..)
            .is_some_and(|streamed| task_complete_fallback_supersedes_final_text(streamed, &text))
    });
    if state.final_text.is_empty() {
        state.push_message_text(&text);
    } else if let Some(start) = superseded_from {
        if had_streamed_text {
            tracing::info!(
                target: "agentdesk::codex_rollout_handoff",
                previous_final_text_len = state.final_text.len(),
                task_complete_fallback_len = text.len(),
                "codex rollout promoted task_complete last_agent_message over streamed text"
            );
        }
        state.replace_message_text_from(start, &text);
    } else if !task_complete_fallback_already_mirrored(&state.final_text, &text) {
        // Real Codex rollouts end the stream with this body; a divergent one is
        // delivered rather than dropped, and surfaced because it is unexpected.
        if had_streamed_text {
            tracing::warn!(
                target: "agentdesk::codex_rollout_handoff",
                streamed_len = state.final_text.len(),
                task_complete_fallback_len = text.len(),
                "codex rollout task_complete last_agent_message diverges from streamed text; appending it"
            );
        }
        state.push_message_text(&text);
    }
    state.saw_assistant_text = true;
}

// Drop only an exact or message-boundary suffix mirror; a mid-message match appends.
// Non-newline whitespace (indentation, NBSP) after the boundary newline is tolerated.
fn task_complete_fallback_already_mirrored(final_text: &str, fallback_text: &str) -> bool {
    let streamed = final_text.trim();
    let fallback = fallback_text.trim();
    if fallback.is_empty() {
        return true;
    }
    let Some(prefix) = streamed.strip_suffix(fallback) else {
        return false;
    };
    let boundary = prefix.trim_end_matches(|c: char| c != '\n' && c.is_whitespace());
    boundary.is_empty() || boundary.ends_with('\n')
}

fn heuristic_finalize_allowed(
    state: &mut RolloutParseState,
    rollout_path: &Path,
    offset: u64,
) -> bool {
    let Some(tmux_session_name) = state.tmux_session_name.as_deref() else {
        return true;
    };
    if !state.seen_any_event_msg {
        return true;
    }

    if !state.heuristic_finalize_waiting_for_completion_logged {
        tracing::warn!(
            rollout_path = %rollout_path.display(),
            offset,
            tmux_session_name,
            "codex rollout heuristic Done deferred until explicit modern TUI completion"
        );
        state.heuristic_finalize_waiting_for_completion_logged = true;
    }
    false
}

#[cfg(test)]
mod child_binding_tests;

#[cfg(test)]
mod tests {
    use super::parser::{observe_rollout_user_prompt, token_count_status};
    use super::*;
    use std::io::Write;
    use std::sync::mpsc;

    #[test]
    fn codex_liveness_confirmed_death_requires_three_probes() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (tx, _rx) = mpsc::channel();
        let mut calls = 0;
        let result = tail_rollout_file_from_offset(file.path(), 0, None, tx, None, || {
            calls += 1;
            PaneLiveness::DeadOrAbsent
        })
        .unwrap();
        assert!(matches!(
            result,
            ReadOutputResult::SessionDied { offset: 0 }
        ));
        assert_eq!(calls, 3, "a single negative must not end the tail");
    }

    #[test]
    fn codex_liveness_growth_during_final_probe_is_read_before_death() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (tx, rx) = mpsc::channel();
        let mut calls = 0;
        let result = tail_rollout_file_from_offset(file.path(), 0, None, tx, None, || {
            calls += 1;
            if calls == 3 {
                std::fs::write(file.path(), concat!(
                    "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"phase\":\"final_answer\",\"content\":[{\"type\":\"output_text\",\"text\":\"late answer\"}]}}\n",
                    "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"last_agent_message\":\"late answer\"}}\n"
                )).unwrap();
            }
            PaneLiveness::DeadOrAbsent
        }).unwrap();
        assert!(
            matches!(result, ReadOutputResult::Completed { .. }),
            "growth during the death probe was lost: {result:?}"
        );
        let done: Vec<_> = rx
            .try_iter()
            .filter_map(|m| match m {
                StreamMessage::Done { result, .. } => Some(result),
                _ => None,
            })
            .collect();
        assert_eq!(done, ["late answer"]);
        assert_eq!(calls, 3);
    }

    fn collect_rollout(lines: &str, start_offset: u64) -> Vec<StreamMessage> {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), lines).unwrap();
        let (tx, rx) = mpsc::channel();

        replay_rollout_file(file.path(), start_offset, &tx).unwrap();
        drop(tx);
        rx.iter().collect()
    }

    /// #5264 PR-B: `outcome()` reports `source_start + state.bytes_read` — the
    /// end of the last COMPLETE rollout record — while `ReadOutputResult`
    /// carries `current_offset`, every raw byte the loop consumed. The two are
    /// equal on every sealed input and diverge only when a torn write leaves
    /// the tail parked mid-record, which is why no suite noticed the
    /// distinction until this test existed.
    ///
    /// The divergence is the whole point: `final_offset` is what the next tail
    /// seeks to. Seeking to the raw offset lands inside the torn record, and
    /// that record is then lost forever — the partial prefix never parses, so
    /// it is never re-emitted either.
    #[test]
    fn codex_tui_final_offset_stops_at_the_last_complete_record_5264() {
        const META: &str =
            r#"{"type":"session_meta","payload":{"id":"final-offset-5264","cwd":"/tmp/repo"}}"#;
        const FIRST: &str = r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"first answer"}]}}"#;
        const SECOND: &str = r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"second answer"}]}}"#;

        // `(current_offset, final_offset)` from one tail that runs to
        // completion. `is_alive` is false and the drain is zero, so the tail
        // finalizes on the first EOF.
        fn tail(body: &str, start_offset: u64) -> (u64, u64) {
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), body).unwrap();
            let (tx, _rx) = mpsc::channel();
            let (result, outcome) = tail_rollout_file_until_assistant_response(
                file.path(),
                start_offset,
                None,
                &tx,
                None,
                || false,
                Duration::ZERO,
                None,
                None,
                true,
                None,
                true,
                None,
                None,
            )
            .unwrap();
            let ReadOutputResult::Completed { offset } = result else {
                panic!("rollout tail did not complete: {result:?}");
            };
            (offset, outcome.final_offset)
        }

        let sealed = format!("{META}\n{FIRST}\n{SECOND}\n");
        // The same bytes, but the writer died 40 bytes into `SECOND` and never
        // wrote its newline — the canonical torn-write shape.
        let torn = format!("{META}\n{FIRST}\n{}", &SECOND[..40]);
        assert!(
            serde_json::from_str::<Value>(&SECOND[..40]).is_err(),
            "the trailing fragment must be unparseable, or it is not a torn record"
        );
        let first_two_records = (META.len() + 1 + FIRST.len() + 1) as u64;
        let all_three_records = sealed.len() as u64;
        let torn_len = torn.len() as u64;

        let sealed_tail = tail(&sealed, 0);
        let torn_tail = tail(&torn, 0);
        // Resuming mid-file: `final_offset` is source-absolute, not a count of
        // bytes read on this pass.
        let resumed_tail = tail(&torn, (META.len() + 1) as u64);

        assert_eq!(
            (sealed_tail, torn_tail, resumed_tail),
            (
                (all_three_records, all_three_records),
                (torn_len, first_two_records),
                (torn_len, first_two_records),
            ),
            "final_offset must be the end of the last COMPLETE record: equal to the raw \
             consumed offset on sealed input, and strictly behind it ({first_two_records} vs \
             {torn_len}) when a torn record trails. Handing back the raw offset instead would \
             seek the next tail into the middle of that record and lose it permanently, since \
             a partial line never parses and so is never re-emitted; handing back the seek \
             offset would replay every record of this turn."
        );
    }

    // #2795 — `find_rollout_by_session_id_under` must match codex rollout
    // filenames by their trailing `-<session_id>.jsonl` suffix so dcserver
    // recovery can re-attach to the live codex pane after a mid-turn restart
    // when the AgentDesk-side relay JSONL is missing.
    #[test]
    fn find_rollout_by_session_id_matches_uuid_suffix() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("2026").join("05").join("27");
        std::fs::create_dir_all(&sub).unwrap();
        let target =
            sub.join("rollout-2026-05-27T05-50-07-019e660d-4859-7522-9cee-8ba7c4e7c743.jsonl");
        std::fs::write(&target, "{}\n").unwrap();
        let unrelated =
            sub.join("rollout-2026-05-27T05-50-07-deadbeef-0000-0000-0000-000000000000.jsonl");
        std::fs::write(&unrelated, "{}\n").unwrap();

        let resolved =
            find_rollout_by_session_id_under(dir.path(), "019e660d-4859-7522-9cee-8ba7c4e7c743");
        assert_eq!(resolved.as_deref(), Some(target.as_path()));
    }

    fn write_rollout(root: &Path, relative: &str, id: &str, cwd: &Path, body: &str) -> PathBuf {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            format!(
                "{}\n{body}",
                serde_json::json!({"type": "session_meta", "payload": {"id": id, "cwd": cwd}})
            ),
        )
        .unwrap();
        path
    }

    #[test]
    fn latest_unclaimed_rollout_skips_rollout_claimed_by_another_tui() {
        let _guard = super::super::rollout_index::lock_cache_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let older = write_rollout(
            dir.path(),
            "old/rollout-old.jsonl",
            "session-old",
            cwd.path(),
            "",
        );
        let newer = write_rollout(
            dir.path(),
            "new/rollout-new.jsonl",
            "session-new",
            cwd.path(),
            "",
        );
        let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        filetime::set_file_mtime(
            &older,
            filetime::FileTime::from_system_time(base + Duration::from_secs(10)),
        )
        .unwrap();
        filetime::set_file_mtime(
            &newer,
            filetime::FileTime::from_system_time(base + Duration::from_secs(20)),
        )
        .unwrap();

        assert_eq!(
            latest_rollout_for_cwd_since(cwd.path(), base, dir.path()).as_deref(),
            Some(newer.as_path()),
            "precondition: unclaimed lookup chooses the newest rollout"
        );

        let claimed = [std::fs::canonicalize(&newer).unwrap()]
            .into_iter()
            .collect::<HashSet<_>>();
        assert_eq!(
            latest_unclaimed_rollout_for_cwd_since(cwd.path(), base, dir.path(), &claimed)
                .as_deref(),
            Some(older.as_path()),
            "rehydrate must not bind two live Codex TUI sessions to the same rollout"
        );
    }

    #[test]
    fn codex_token_count_context_uses_last_usage_not_total_usage() {
        let payload = serde_json::json!({
            "info": {
                "last_token_usage": {
                    "input_tokens": 117_600_u64,
                    "cached_input_tokens": 100_000_u64,
                    "output_tokens": 50_u64
                },
                "total_token_usage": {
                    "input_tokens": 2_300_000_u64,
                    "cached_input_tokens": 2_200_000_u64,
                    "output_tokens": 41_600_u64
                }
            }
        });

        match token_count_status(&payload).expect("last_token_usage should emit status") {
            StreamMessage::StatusUpdate {
                input_tokens,
                cache_read_tokens,
                output_tokens,
                ..
            } => {
                assert_eq!(input_tokens, Some(17_600));
                assert_eq!(cache_read_tokens, Some(100_000));
                assert_eq!(output_tokens, Some(50));
                let usage = crate::db::turns::TurnTokenUsage {
                    input_tokens: input_tokens.unwrap_or(0),
                    cache_create_tokens: 0,
                    cache_read_tokens: cache_read_tokens.unwrap_or(0),
                    output_tokens: output_tokens.unwrap_or(0),
                };
                assert_eq!(usage.context_occupancy_input_tokens(), 117_600);
            }
            other => panic!("expected StatusUpdate, got {other:?}"),
        }
    }

    #[test]
    fn codex_token_count_total_only_keeps_context_unknown() {
        let payload = serde_json::json!({
            "info": {
                "total_token_usage": {
                    "input_tokens": 2_300_000_u64,
                    "cached_input_tokens": 2_200_000_u64,
                    "output_tokens": 41_600_u64
                }
            }
        });

        match token_count_status(&payload).expect("total output can still emit telemetry") {
            StreamMessage::StatusUpdate {
                input_tokens,
                cache_read_tokens,
                output_tokens,
                ..
            } => {
                assert_eq!(input_tokens, None);
                assert_eq!(cache_read_tokens, None);
                assert_eq!(output_tokens, Some(41_600));
            }
            other => panic!("expected StatusUpdate, got {other:?}"),
        }
    }

    #[test]
    fn starts_at_known_offset_to_avoid_stale_replay() {
        let stale = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"stale"}]}}"#,
            "\n",
        );
        let fresh = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"fresh"}]}}"#,
            "\n",
        );
        let messages = collect_rollout(&format!("{stale}{fresh}"), stale.len() as u64);

        assert!(messages.iter().all(
            |message| !matches!(message, StreamMessage::Text { content } if content == "stale")
        ));
        assert!(messages.iter().any(
            |message| matches!(message, StreamMessage::Text { content } if content == "fresh")
        ));
    }

    #[test]
    fn resumed_tail_reads_prior_rollout_append_from_known_offset() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let stale = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"stale"}]}}"#,
            "\n",
        );
        let prior = write_rollout(
            dir.path(),
            "rollout-old.jsonl",
            "session-1",
            cwd.path(),
            stale,
        );
        let offset = std::fs::metadata(&prior).unwrap().len();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&prior)
            .unwrap()
            .write_all(
                concat!(
                    r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"fresh append"}]}}"#,
                    "\n",
                )
                .as_bytes(),
            )
            .unwrap();
        let (tx, rx) = mpsc::channel();

        tail_resumed_rollout_for_session_with_options(
            cwd.path(),
            "session-1",
            &prior,
            offset,
            SystemTime::now(),
            dir.path(),
            tx,
            None,
            || false,
            RolloutTailOptions {
                wait_for_rollout: Duration::from_millis(10),
                terminal_drain: Duration::ZERO,
                assistant_response_deadline: None,
                pending_tool_call_deadline: None,
                enable_task_complete_fast_path: true,
                legacy_terminal_drain: None,
                apply_pending_tool_deadline_without_assistant_text: true,
                tmux_session_name: None,
                discord_origin_prompt: None,
                pane_busy_probe: None,
                pane_busy_veto_cap: Duration::from_secs(DEFAULT_PANE_BUSY_VETO_CAP_SECS),
                terminal_range_eligible: false,
                own_turn: None,
                launch_context: None,
            },
        )
        .unwrap();

        let messages = rx.iter().collect::<Vec<_>>();
        assert!(messages.iter().all(
            |message| !matches!(message, StreamMessage::Text { content } if content == "stale")
        ));
        assert!(matches!(
            messages.last(),
            Some(StreamMessage::Done { result, session_id })
                if result == "fresh append" && session_id.as_deref() == Some("session-1")
        ));
    }

    #[test]
    fn terminal_drain_holds_final_line_without_newline() {
        let messages = collect_rollout(
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"final no newline"}]}}"#,
            0,
        );

        assert!(!messages.iter().any(
            |message| matches!(message, StreamMessage::Text { content } if content == "final no newline")
        ));
        assert!(
            !messages
                .iter()
                .any(|message| matches!(message, StreamMessage::Done { .. }))
        );
    }

    #[test]
    fn assistant_response_deadline_emits_timeout_done() {
        // #2182 follow-up: when the rollout stays at EOF past the deadline
        // and no assistant text has appeared, the tailer must emit a
        // terminal Done so the upstream turn unblocks.
        let dir = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let rollout = write_rollout(
            dir.path(),
            "rollout-timeout.jsonl",
            "session-timeout",
            cwd.path(),
            "",
        );
        let (tx, rx) = mpsc::channel();
        let (result, _outcome) = tail_rollout_file_until_assistant_response(
            &rollout,
            0,
            None,
            &tx,
            None,
            || true, // pane stays alive — only the deadline rescues us
            Duration::ZERO,
            Some(Duration::from_millis(150)),
            None,
            true,
            None,
            true,
            None,
            None,
        )
        .unwrap();
        drop(tx);
        assert!(matches!(result, ReadOutputResult::Completed { .. }));
        let messages: Vec<_> = rx.iter().collect();
        let done = messages
            .iter()
            .rev()
            .find(|message| matches!(message, StreamMessage::Done { .. }));
        assert!(matches!(
            done,
            Some(StreamMessage::Done { result, .. }) if result.contains("timed out")
        ));
    }

    /// Activity refreshes the idle clock; the total active window exceeds the deadline.
    #[test]
    fn idle_deadline_survives_continuous_nonassistant_activity() {
        use std::cell::Cell;
        use std::io::Write;
        struct ActivityClock<'a> {
            at: Cell<Instant>,
            records: Cell<usize>,
            rollout: &'a Path,
        }
        impl following_source::TailClock for ActivityClock<'_> {
            fn now(&self) -> Instant {
                self.at.get()
            }
            fn sleep(&self, duration: Duration) {
                self.at.set(self.at.get() + duration);
                if self.records.get() < 5 {
                    let mut file = std::fs::OpenOptions::new()
                        .append(true)
                        .open(self.rollout)
                        .unwrap();
                    file.write_all(
                        b"{\"type\":\"response_item\",\"payload\":{\"type\":\"reasoning\"}}\n",
                    )
                    .unwrap();
                    self.records.set(self.records.get() + 1);
                }
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let rollout = write_rollout(
            dir.path(),
            "rollout-idle-active.jsonl",
            "session-idle-active",
            cwd.path(),
            "",
        );
        let started = Instant::now();
        let clock = ActivityClock {
            at: Cell::new(started),
            records: Cell::new(0),
            rollout: &rollout,
        };
        let (tx, rx) = mpsc::channel();
        let (result, outcome) = following_source::tests::tail_with_clock(
            (&rollout, 0, None),
            &tx,
            None,
            || clock.records.get() < 5,
            RolloutTailOptions {
                terminal_drain: Duration::ZERO,
                assistant_response_deadline: Some(Duration::from_millis(200)),
                ..Default::default()
            },
            &clock,
        )
        .unwrap();
        drop(tx);
        let messages: Vec<_> = rx.iter().collect();
        assert_eq!(clock.records.get(), 5);
        assert!(clock.at.get().duration_since(started) > Duration::from_millis(200));
        assert_eq!(
            outcome.final_offset,
            std::fs::metadata(&rollout).unwrap().len()
        );
        assert!(
            matches!(result, ReadOutputResult::SessionDied { .. }),
            "live activity must keep the idle timer from firing; got {result:?}"
        );
        assert!(
            !messages
                .iter()
                .any(|m| matches!(m, StreamMessage::Done { result, .. }
            if result.contains("timed out") || result.contains("idle"))),
            "no timeout during activity: {messages:?}"
        );
    }

    #[test]
    fn relay_suppression_drops_post_cancel_output() {
        // #2172 cancel boundary: once the cancel token flips, the rollout
        // tail MUST stop emitting StreamMessages — even for lines that were
        // already buffered or are written to the rollout AFTER cancel. The
        // bridge / Discord must not see a single post-cancel frame for the
        // cancelled turn.
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let prefix = serde_json::json!({"type": "session_meta", "payload": {"id": "cancel-suppress", "cwd": cwd.path()}}).to_string() + "\n";
        let rollout = dir.path().join("rollout-cancel.jsonl");
        std::fs::write(&rollout, &prefix).unwrap();

        let token = Arc::new(CancelToken::new());
        let (tx, rx) = mpsc::channel();

        // Spawn the tail. We cancel before any assistant text appears, then
        // append a "post_cancel" assistant message and verify it is never
        // delivered.
        let tail_token = token.clone();
        let tail_path = rollout.clone();
        let handle = std::thread::spawn(move || {
            tail_rollout_file_until_assistant_response(
                &tail_path,
                0,
                None,
                &tx,
                Some(tail_token),
                || true,
                Duration::ZERO,
                Some(Duration::from_secs(5)),
                None,
                true,
                None,
                true,
                None,
                None,
            )
        });

        // Let the tail consume session_meta and reach the EOF wait.
        std::thread::sleep(Duration::from_millis(50));

        // Fire the cancel BEFORE writing more rollout content, so the tail
        // observes cancel in the wait loop AND the relay-suppression
        // sender drops the post-cancel append even if a race lets the read
        // pick it up.
        token
            .cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);

        // Append a post-cancel assistant text that, without suppression,
        // would be relayed to Discord as part of the cancelled turn.
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&rollout)
            .unwrap();
        file.write_all(
            br#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"post_cancel"}]}}
"#,
        )
        .unwrap();
        drop(file);

        let (result, _outcome) = handle.join().unwrap().unwrap();
        assert!(
            matches!(result, ReadOutputResult::Cancelled { .. }),
            "tail must surface Cancelled after the token flips, got {:?}",
            result
        );

        let messages: Vec<_> = rx.try_iter().collect();
        assert!(
            messages.iter().all(|m| !matches!(
                m,
                StreamMessage::Text { content } if content.contains("post_cancel")
            )),
            "post-cancel rollout content must NOT be relayed; got messages={:?}",
            messages
        );
        assert!(
            messages
                .iter()
                .all(|m| !matches!(m, StreamMessage::Done { .. })),
            "post-cancel Done must NOT be relayed; got messages={:?}",
            messages
        );
    }

    #[test]
    fn two_segments_with_long_pause_emits_full_response() {
        // #2419 regression: codex CLI emits assistant text in
        // burst-pause-burst patterns. With the old 750ms drain a >1s inter-
        // segment silence caused the tailer to emit Done and shut down,
        // truncating Discord relay. With drain=2s the second segment must
        // still land in the same turn after a 1s pause.
        let dir = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let prefix = serde_json::json!({"type": "session_meta", "payload": {"id": "two-seg", "cwd": cwd.path()}}).to_string() + "\n";
        let rollout = dir.path().join("rollout-two-seg.jsonl");
        std::fs::write(&rollout, &prefix).unwrap();
        // First segment is present from the start so the tail picks it up
        // and starts the drain countdown.
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&rollout)
            .unwrap();
        file.write_all(
            br#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"segment1"}]}}
"#,
        )
        .unwrap();
        drop(file);

        let (tx, rx) = mpsc::channel();
        let tail_path = rollout.clone();
        let handle = std::thread::spawn(move || {
            tail_rollout_file_until_assistant_response(
                &tail_path,
                0,
                None,
                &tx,
                None,
                || true,
                Duration::from_secs(2),
                Some(Duration::from_secs(10)),
                None,
                true,
                None,
                true,
                None,
                None,
            )
        });

        // Pause longer than the old 750ms default but shorter than the new
        // 2s drain used here. The tailer must NOT have finished yet.
        std::thread::sleep(Duration::from_millis(1100));

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&rollout)
            .unwrap();
        file.write_all(
            br#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"segment2"}]}}
"#,
        )
        .unwrap();
        drop(file);

        let (result, _outcome) = handle.join().unwrap().unwrap();
        assert!(matches!(result, ReadOutputResult::Completed { .. }));
        let messages: Vec<_> = rx.iter().collect();
        assert!(
            messages
                .iter()
                .any(|m| matches!(m, StreamMessage::Text { content } if content == "segment1")),
            "segment1 must be emitted; got {:?}",
            messages
        );
        assert!(
            messages.iter().any(
                |m| matches!(m, StreamMessage::Text { content } if content.trim() == "segment2")
            ),
            "segment2 must be emitted after the inter-segment pause; got {:?}",
            messages
        );
        // Done's `result` accumulates both segments separated by blank line.
        assert!(matches!(
            messages.last(),
            Some(StreamMessage::Done { result, .. })
                if result.contains("segment1") && result.contains("segment2")
        ));
    }

    #[test]
    fn tool_search_pause_does_not_emit_premature_done() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let prefix = serde_json::json!({"type": "session_meta", "payload": {"id": "tool-search-pause", "cwd": cwd.path()}}).to_string() + "\n";
        let rollout = dir.path().join("rollout-tool-search-pause.jsonl");
        std::fs::write(&rollout, &prefix).unwrap();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&rollout)
            .unwrap();
        file.write_all(
            br#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"segment1"}]}}
{"type":"response_item","payload":{"type":"tool_search_call","call_id":"search-1","status":"in_progress"}}
"#,
        )
        .unwrap();
        drop(file);

        let (tx, rx) = mpsc::channel();
        let tail_path = rollout.clone();
        let handle = std::thread::spawn(move || {
            tail_rollout_file_until_assistant_response(
                &tail_path,
                0,
                None,
                &tx,
                None,
                || true,
                Duration::from_millis(150),
                Some(Duration::from_secs(10)),
                None,
                true,
                None,
                true,
                None,
                None,
            )
        });

        std::thread::sleep(Duration::from_millis(600));

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&rollout)
            .unwrap();
        file.write_all(
            br#"{"type":"response_item","payload":{"type":"tool_search_output","call_id":"search-1","status":"completed"}}
{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"segment2"}]}}
"#,
        )
        .unwrap();
        drop(file);

        let (result, _outcome) = handle.join().unwrap().unwrap();
        assert!(matches!(result, ReadOutputResult::Completed { .. }));
        let messages: Vec<_> = rx.iter().collect();
        assert!(
            messages.iter().any(
                |m| matches!(m, StreamMessage::Text { content } if content.trim() == "segment2")
            ),
            "segment2 must be emitted after the tool_search output resolves; got {:?}",
            messages
        );
        assert!(matches!(
            messages.last(),
            Some(StreamMessage::Done { result, .. })
                if result.contains("segment1") && result.contains("segment2")
        ));
    }

    #[test]
    fn progress_event_msg_refreshes_drain_clock() {
        // #2477: Codex progress/subagent event_msg records may not produce a
        // visible StreamMessage. They still indicate the turn is active, so
        // they must refresh the drain clock between assistant bursts.
        let dir = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let prefix = serde_json::json!({"type": "session_meta", "payload": {"id": "progress-pause", "cwd": cwd.path()}}).to_string() + "\n";
        let rollout = dir.path().join("rollout-progress-pause.jsonl");
        std::fs::write(&rollout, &prefix).unwrap();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&rollout)
            .unwrap();
        file.write_all(
            br#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"segment1"}]}}
"#,
        )
        .unwrap();
        drop(file);

        let (tx, rx) = mpsc::channel();
        let tail_path = rollout.clone();
        let handle = std::thread::spawn(move || {
            tail_rollout_file_until_assistant_response(
                &tail_path,
                0,
                None,
                &tx,
                None,
                || true,
                Duration::from_millis(300),
                Some(Duration::from_secs(10)),
                None,
                true,
                None,
                true,
                None,
                None,
            )
        });

        std::thread::sleep(Duration::from_millis(150));
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&rollout)
            .unwrap();
        file.write_all(
            br#"{"type":"event_msg","payload":{"type":"exec_command_progress","message":"still running"}}
"#,
        )
        .unwrap();
        drop(file);

        std::thread::sleep(Duration::from_millis(200));
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&rollout)
            .unwrap();
        file.write_all(
            br#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"segment2"}]}}
{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":"segment1\n\nsegment2"}}
"#,
        )
        .unwrap();
        drop(file);

        let (result, _outcome) = handle.join().unwrap().unwrap();
        assert!(matches!(result, ReadOutputResult::Completed { .. }));
        let messages: Vec<_> = rx.iter().collect();
        assert!(
            messages.iter().any(
                |m| matches!(m, StreamMessage::Text { content } if content.trim() == "segment2")
            ),
            "segment2 must be emitted after progress-only activity refreshes drain; got {:?}",
            messages
        );
        assert!(matches!(
            messages.last(),
            Some(StreamMessage::Done { result, .. })
                if result.contains("segment1") && result.contains("segment2")
        ));
    }

    #[test]
    fn launch_discord_prompt_suppresses_late_rollout_user_message() {
        let tmux_session_name = format!("AgentDesk-codex-launch-dedupe-{}", std::process::id());
        let json = serde_json::json!({
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [
                    { "type": "input_text", "text": "slow launch prompt" }
                ]
            }
        });
        let mut state = RolloutParseState {
            tmux_session_name: Some(tmux_session_name.clone()),
            discord_origin_prompt: Some("slow launch prompt".to_string()),
            ..RolloutParseState::default()
        };

        observe_rollout_user_prompt(&json, &mut state);

        assert!(state.discord_origin_prompt.is_none());
        assert_eq!(
            crate::services::tui_prompt_dedupe::observe_prompt_by_tmux(
                "codex",
                &tmux_session_name,
                "slow launch prompt",
            ),
            crate::services::tui_prompt_dedupe::PromptObservation::SuppressedRecentDuplicate
        );
    }

    fn pending_tool_rollout() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout-stuck.jsonl");
        std::fs::write(
            &rollout,
            concat!(
                r#"{"type":"session_meta","payload":{"id":"stuck-tool","cwd":"/tmp/repo"}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"hello"}]}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"function_call","name":"never_returns","arguments":"{}","call_id":"c-stuck"}}"#,
                "\n",
            ),
        )
        .unwrap();
        (dir, rollout)
    }

    #[test]
    fn fresh_pane_busy_signal_vetoes_pending_tool_deadline_done() {
        let (_dir, rollout) = pending_tool_rollout();
        let (tx, rx) = mpsc::channel();
        let (cancel_tx, cancel_rx) = mpsc::channel();
        let path = rollout.clone();
        let handle = std::thread::spawn(move || {
            tail_rollout_file_until_assistant_response_with_pane_busy_probe(
                &path,
                0,
                None,
                &tx,
                None,
                || true,
                RolloutTailOptions {
                    terminal_drain: Duration::from_secs(60),
                    assistant_response_deadline: Some(Duration::from_secs(60)),
                    pending_tool_call_deadline: Some(Duration::from_millis(100)),
                    legacy_terminal_drain: None,
                    pane_busy_probe: Some(Box::new(move || {
                        if cancel_rx.try_recv().is_ok() {
                            super::super::input::CodexPaneBusySignal::Idle
                        } else {
                            super::super::input::CodexPaneBusySignal::Fresh
                        }
                    })),
                    ..RolloutTailOptions::default()
                },
            )
        });

        std::thread::sleep(Duration::from_millis(250));
        let early = rx.try_iter().collect::<Vec<_>>();
        assert!(
            early
                .iter()
                .all(|message| !matches!(message, StreamMessage::Done { .. })),
            "fresh pane-busy evidence must veto deadline Done: {early:?}"
        );

        cancel_tx.send(()).unwrap();
        let (result, _outcome) = handle.join().unwrap().unwrap();
        assert!(matches!(result, ReadOutputResult::Completed { .. }));
        assert!(
            rx.iter()
                .any(|message| matches!(message, StreamMessage::Done { .. }))
        );
    }

    /// Helper that exercises the real read loop (not `replay_rollout_file`),
    /// so we can observe the EOF drain vs `task_complete` fast-path
    /// interaction. The `is_alive` closure flips to `false` once the rollout
    /// has been fully written, mirroring the production `pane_alive` signal.
    fn run_tail_with_options(
        body: &str,
        drain: Duration,
        deadline: Option<Duration>,
        enable_task_complete_fast_path: bool,
    ) -> (Vec<StreamMessage>, Duration) {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            file.path(),
            format!(
                "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"task-complete-test\",\"cwd\":\"/tmp/repo\"}}}}\n{}",
                body
            ),
        )
        .unwrap();
        let (tx, rx) = mpsc::channel();
        let started = Instant::now();
        let alive = std::sync::atomic::AtomicBool::new(true);
        // pane stays alive for the entire read — only the fast-path / drain
        // should be able to terminate the tail. Once the read returns we
        // capture the elapsed wall time so the assertion can verify the
        // fast-path beat the drain.
        let (result, _outcome) = tail_rollout_file_until_assistant_response(
            file.path(),
            0,
            None,
            &tx,
            None,
            || alive.load(std::sync::atomic::Ordering::Relaxed),
            drain,
            deadline,
            None,
            enable_task_complete_fast_path,
            None,
            true,
            None,
            None,
        )
        .unwrap();
        let elapsed = started.elapsed();
        drop(tx);
        assert!(matches!(result, ReadOutputResult::Completed { .. }));
        (rx.iter().collect(), elapsed)
    }

    #[test]
    fn commentary_phase_does_not_finalize_before_final_answer() {
        // Codex TUI can emit an intermediate assistant message with
        // `phase=commentary` long before the final answer. The EOF drain
        // must not treat that progress update as the final Done payload.
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            file.path(),
            concat!(
                r#"{"type":"session_meta","payload":{"id":"commentary-final","cwd":"/tmp/repo"}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"working first"}]}}"#,
                "\n",
            ),
        )
        .unwrap();
        let (tx, rx) = mpsc::channel();
        let path = file.path().to_path_buf();
        let handle = std::thread::spawn(move || {
            tail_rollout_file_until_assistant_response(
                &path,
                0,
                None,
                &tx,
                None,
                || true,
                Duration::from_millis(100),
                Some(Duration::from_secs(5)),
                None,
                true,
                None,
                true,
                None,
                None,
            )
        });

        std::thread::sleep(Duration::from_millis(350));
        let early_messages = rx.try_iter().collect::<Vec<_>>();
        assert!(
            early_messages
                .iter()
                .any(|message| matches!(message, StreamMessage::Text { content } if content == "working first")),
            "commentary text should still stream: {:?}",
            early_messages
        );
        assert!(
            early_messages
                .iter()
                .all(|message| !matches!(message, StreamMessage::Done { .. })),
            "commentary must not finalize the turn: {:?}",
            early_messages
        );

        let mut writer = std::fs::OpenOptions::new()
            .append(true)
            .open(file.path())
            .unwrap();
        writer
            .write_all(
                br#"{"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"final answer"}]}}
{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":"final answer"}}
"#,
            )
            .unwrap();
        drop(writer);

        let (result, _outcome) = handle.join().unwrap().unwrap();
        assert!(matches!(result, ReadOutputResult::Completed { .. }));
        let remaining = rx.iter().collect::<Vec<_>>();
        // #3343 round 2: commentary is now part of BOTH the streamed surface and
        // `final_text` (the mirror property — the frozen consumer push_str's
        // every Text chunk, commentary included, into `full_response`). The
        // canonical body is therefore the boundary-joined commentary + final
        // answer, which is exactly what the streamed accumulation produces. The
        // test's core invariant — commentary must NOT finalize the turn before
        // the final answer arrives — is still asserted by the pre-final-answer
        // `early_messages` check above.
        assert!(
            matches!(
                remaining.last(),
                Some(StreamMessage::Done { result, .. }) if result == "working first\n\nfinal answer"
            ),
            "final Done must carry the boundary-joined commentary + final answer, got {:?}",
            remaining
        );
    }

    #[test]
    fn task_complete_last_agent_message_promotes_full_body_over_streamed_tail() {
        let mut full_body = String::from("[E2E:E15:BEGIN]\n");
        for line in 1..=160 {
            full_body.push_str(&format!("E15-LINE-{line:03}\n"));
            if line == 80 {
                full_body.push_str("[E2E:E15:MID]\n");
            }
        }
        full_body.push_str("[E2E:E15:END]");
        let mut streamed_tail = String::new();
        for line in 150..=160 {
            streamed_tail.push_str(&format!("E15-LINE-{line:03}\n"));
        }
        streamed_tail.push_str("[E2E:E15:END]");
        let body = [
            serde_json::json!({
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "assistant",
                    "phase": "final_answer",
                    "content": [{"type": "output_text", "text": streamed_tail.clone()}]
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "event_msg",
                "payload": {
                    "type": "task_complete",
                    "turn_id": "t1",
                    "last_agent_message": full_body.clone()
                }
            })
            .to_string(),
        ]
        .join("\n")
            + "\n";

        let messages = collect_rollout(&body, 0);

        assert!(
            messages
                .iter()
                .any(|message| matches!(message, StreamMessage::Text { content } if content == &streamed_tail)),
            "streamed handoff should still expose the raw tail text event: {messages:?}"
        );
        assert!(matches!(
            messages.last(),
            Some(StreamMessage::Done { result, .. }) if result == &full_body
        ));
    }

    #[tokio::test]
    async fn codex_stop_hook_emits_done_before_drain() {
        use axum::body::Body;
        use axum::http::{Method, Request};
        use tower::ServiceExt;

        let session = format!(
            "agentdesk-codex-rollout-hook-done-{}",
            uuid::Uuid::new_v4().simple()
        );
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            file.path(),
            concat!(
                r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"ready by hook"}]}}"#,
                "\n",
            ),
        )
        .unwrap();
        let (tx, rx) = mpsc::channel();
        let path = file.path().to_path_buf();
        let started = Instant::now();
        let tail_session = session.clone();
        let handle = std::thread::spawn(move || {
            tail_rollout_file_until_assistant_response(
                &path,
                0,
                None,
                &tx,
                None,
                || true,
                Duration::from_secs(30),
                Some(Duration::from_secs(60)),
                None,
                true,
                None,
                true,
                Some(tail_session),
                None,
            )
        });

        std::thread::sleep(Duration::from_millis(250));
        let app = crate::services::claude_tui::hook_server::hook_receiver_router();
        let response = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/hooks/codex/Stop?session_id={session}"))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"hook_event_name":"Stop"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::ACCEPTED);

        let (result, _outcome) = handle.join().unwrap().unwrap();
        assert!(matches!(result, ReadOutputResult::Completed { .. }));
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "Codex Stop hook must short-circuit the 30s drain (took {:?})",
            elapsed
        );

        let messages = rx.iter().collect::<Vec<_>>();
        assert!(matches!(
            messages.last(),
            Some(StreamMessage::Done { result, .. }) if result == "ready by hook"
        ));
    }

    #[test]
    fn task_complete_waits_for_pending_tool_call_output() {
        // #2423: codex may emit `task_complete` while the matching
        // `function_call_output` line is still buffered. The
        // `pending_tool_call_depth` guard must hold the fast-path until
        // the output is observed so the relay does not drop the final
        // tool result.
        let body = concat!(
            r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"date\"}","call_id":"call-1"}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":"after tool"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"call-1","output":"final tool output"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"after tool"}]}}"#,
            "\n",
        );
        // Use a long drain so the fast-path is the only thing that can
        // terminate the tail in a reasonable amount of time.
        let (messages, elapsed) = run_tail_with_options(
            body,
            Duration::from_secs(30),
            Some(Duration::from_secs(60)),
            true,
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "fast-path should fire once tool depth drains (took {:?})",
            elapsed
        );

        // Final tool output MUST have been relayed before Done.
        let tool_result_idx = messages
            .iter()
            .position(|m| matches!(m, StreamMessage::ToolResult { content, .. } if content.contains("final tool output")));
        let done_idx = messages
            .iter()
            .position(|m| matches!(m, StreamMessage::Done { .. }));
        assert!(
            tool_result_idx.is_some(),
            "final ToolResult must be in the stream: {:?}",
            messages
        );
        assert!(done_idx.is_some(), "Done must be emitted: {:?}", messages);
        assert!(
            tool_result_idx.unwrap() < done_idx.unwrap(),
            "ToolResult MUST precede Done (got {:?})",
            messages
        );
        assert!(matches!(
            messages.last(),
            Some(StreamMessage::Done { result, .. }) if result == "after tool"
        ));
    }

    #[test]
    fn legacy_cli_long_pause_does_not_emit_premature_done() {
        // #2453: a legacy Codex CLI (no `event_msg` records at all) emits
        // assistant text in burst-pause-burst. With the old uniform 5s
        // terminal drain a >5s pause would Done after burst1, truncating
        // burst2. The `legacy_terminal_drain` bump (15s default) must
        // absorb a 6s inter-burst pause and let burst2 land in the same
        // turn.
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let prefix = serde_json::json!({"type": "session_meta", "payload": {"id": "legacy-burst", "cwd": cwd.path()}}).to_string() + "\n";
        let rollout = dir.path().join("rollout-legacy-burst.jsonl");
        std::fs::write(&rollout, &prefix).unwrap();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&rollout)
            .unwrap();
        file.write_all(
            br#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"burst1"}]}}
"#,
        )
        .unwrap();
        drop(file);

        let (tx, rx) = mpsc::channel();
        let tail_path = rollout.clone();
        let handle = std::thread::spawn(move || {
            tail_rollout_file_until_assistant_response(
                &tail_path,
                0,
                None,
                &tx,
                None,
                || true,
                // Base drain stays 1s (legacy CLIs still need a *short* base
                // so the test runs fast). The legacy override (3s) is what
                // matters here — without #2453 the inter-burst silence of
                // 1.5s would fire the drain prematurely.
                Duration::from_secs(1),
                Some(Duration::from_secs(30)),
                None,
                true,
                Some(Duration::from_secs(3)),
                true,
                None,
                None,
            )
        });

        // Sleep 1.5s — past the base 1s drain but well inside the legacy 3s
        // drain. Without #2453, burst1's Done would already have fired.
        std::thread::sleep(Duration::from_millis(1500));

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&rollout)
            .unwrap();
        file.write_all(
            br#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"burst2"}]}}
"#,
        )
        .unwrap();
        drop(file);

        let (result, _outcome) = handle.join().unwrap().unwrap();
        assert!(matches!(result, ReadOutputResult::Completed { .. }));
        let messages: Vec<_> = rx.iter().collect();
        assert!(
            messages
                .iter()
                .any(|m| matches!(m, StreamMessage::Text { content } if content == "burst1")),
            "burst1 must be emitted; got {:?}",
            messages
        );
        assert!(
            messages.iter().any(
                |m| matches!(m, StreamMessage::Text { content } if content.trim() == "burst2")
            ),
            "burst2 must be emitted after the legacy-drain-protected pause; got {:?}",
            messages
        );
        assert!(matches!(
            messages.last(),
            Some(StreamMessage::Done { result, .. })
                if result.contains("burst1") && result.contains("burst2")
        ));
    }

    #[test]
    fn tool_first_pending_call_deadline_fires_without_assistant_text() {
        // #2429 HIGH 2: a `function_call` emitted BEFORE any assistant
        // text that never resolves used to fall back to the 30 min
        // assistant_response_deadline. With
        // `apply_pending_tool_deadline_without_assistant_text=true` (the
        // default) the bounded pending-tool deadline now fires, surfacing
        // a tool-first warning so the bridge can advance.
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout-tool-first.jsonl");
        let initial = concat!(
            r#"{"type":"session_meta","payload":{"id":"tool-first","cwd":"/tmp/repo"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"function_call","name":"hang","arguments":"{}","call_id":"hang-1"}}"#,
            "\n",
        );
        std::fs::write(&rollout, initial).unwrap();
        let mut writer = std::fs::OpenOptions::new()
            .append(true)
            .open(&rollout)
            .unwrap();
        writer.write_all(b"").unwrap();
        drop(writer);

        let (tx, rx) = mpsc::channel();
        let (result, _outcome) = tail_rollout_file_until_assistant_response(
            &rollout,
            0,
            None,
            &tx,
            None,
            || true, // pane stays alive — only the deadline rescues us
            Duration::from_secs(60),
            // Long global deadline so we KNOW the tool-call deadline is
            // what fires, not the assistant-response deadline.
            Some(Duration::from_secs(60)),
            // Short bounded recovery deadline.
            Some(Duration::from_millis(200)),
            true,
            None,
            // The behaviour under test.
            true,
            None,
            None,
        )
        .unwrap();
        drop(tx);
        assert!(matches!(result, ReadOutputResult::Completed { .. }));
        let messages: Vec<_> = rx.iter().collect();
        let done = messages
            .iter()
            .find_map(|m| {
                if let StreamMessage::Done { result, .. } = m {
                    Some(result.as_str())
                } else {
                    None
                }
            })
            .expect("tool-first Done must be emitted by the pending-tool deadline");
        assert!(
            done.contains("before any assistant text"),
            "tool-first Done should carry the no-text warning copy; got {:?}",
            done
        );
    }

    // #3343: collect the streamed text chunks in emission order so the
    // boundary-separator assertions read the surface a frozen
    // watcher/bridge `push_str(&content)` consumer would concatenate.
    fn streamed_text_chunks(messages: &[StreamMessage]) -> Vec<String> {
        messages
            .iter()
            .filter_map(|m| match m {
                StreamMessage::Text { content } => Some(content.clone()),
                _ => None,
            })
            .collect()
    }

    // #3343 (1) — pins the bug. Two DISTINCT assistant `response_item/message`
    // records (the real Codex rollout shape) must NOT collapse into a
    // `보겠습니다.로그` wall when their `StreamMessage::Text` content is appended
    // with a raw `push_str`. The second chunk must carry a `\n\n` boundary so
    // the joined surface separates the two messages. FAILS on base, where the
    // emitted Text is the raw `text` with no separator.
    #[test]
    fn distinct_codex_messages_join_with_paragraph_boundary() {
        let messages = collect_rollout(
            concat!(
                r#"{"type":"session_meta","payload":{"id":"sep-1","cwd":"/tmp/repo"}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"로그 꼬리를 확인해 보겠습니다."}]}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"release workspace 정리를 진행합니다."}]}}"#,
                "\n",
            ),
            0,
        );
        let chunks = streamed_text_chunks(&messages);
        assert_eq!(chunks.len(), 2, "two distinct messages -> two chunks");
        assert_eq!(chunks[0], "로그 꼬리를 확인해 보겠습니다.");
        // The boundary travels with the second chunk so the frozen consumer's
        // raw push_str renders readable separation.
        assert_eq!(chunks[1], "\n\nrelease workspace 정리를 진행합니다.");

        let joined = chunks.concat();
        assert!(
            joined.contains("보겠습니다.\n\nrelease workspace"),
            "distinct Codex messages must keep a paragraph boundary, not \
             collapse into `보겠습니다.release`; got {joined:?}"
        );
        assert!(
            !joined.contains("보겠습니다.release"),
            "the unseparated `문장.다음문장` wall must not appear; got {joined:?}"
        );
    }

    // #3343 r2 review P2 — commentary-only turn whose `task_complete` carries
    // the SAME body as the mirrored commentary must not duplicate it in
    // `final_text`. FAILS on 26fa75fd4: the `!saw_assistant_text` append path
    // ignored the already-mirrored commentary and appended the fallback again.
    #[test]
    fn commentary_only_task_complete_does_not_duplicate_body() {
        let body = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"중간 점검 코멘트입니다."}]}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":"중간 점검 코멘트입니다."}}"#,
            "\n",
        );
        let (messages, _elapsed) = run_tail_with_options(
            body,
            Duration::from_secs(30),
            Some(Duration::from_secs(60)),
            true,
        );
        let Some(StreamMessage::Done { result, .. }) = messages.last() else {
            panic!("turn must finalize with Done, got {messages:?}");
        };
        assert_eq!(
            result.matches("중간 점검 코멘트입니다.").count(),
            1,
            "commentary-only task_complete must carry the body exactly once: {result:?}"
        );
        // Superset fallback still supersedes the mirrored commentary (replace,
        // not append): the authoritative terminal body wins without doubling.
        let body = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"코멘트 본문."}]}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":"서문.\n\n코멘트 본문."}}"#,
            "\n",
        );
        let (messages, _elapsed) = run_tail_with_options(
            body,
            Duration::from_secs(30),
            Some(Duration::from_secs(60)),
            true,
        );
        let Some(StreamMessage::Done { result, .. }) = messages.last() else {
            panic!("turn must finalize with Done, got {messages:?}");
        };
        assert_eq!(
            result.matches("코멘트 본문.").count(),
            1,
            "superseding fallback must replace, never double: {result:?}"
        );
        assert!(result.starts_with("서문."), "{result:?}");
    }

    // #3343 r3 review P2 — a short canonical terminal body that appears only
    // as a mid-sentence SUBSTRING of the mirrored commentary is genuinely new
    // and must append, not drop. FAILS on the r2 fix: arbitrary
    // `contains(text.trim())` treated the embedded quote as already mirrored
    // and finalized on the commentary alone.
    #[test]
    fn task_complete_substring_of_commentary_still_lands() {
        let body = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"검증이 끝나면 VERDICT: CLEAN 으로 보고하겠습니다."}]}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":"VERDICT: CLEAN"}}"#,
            "\n",
        );
        let (messages, _elapsed) = run_tail_with_options(
            body,
            Duration::from_secs(30),
            Some(Duration::from_secs(60)),
            true,
        );
        let Some(StreamMessage::Done { result, .. }) = messages.last() else {
            panic!("turn must finalize with Done, got {messages:?}");
        };
        assert!(
            result.trim_end().ends_with("VERDICT: CLEAN"),
            "terminal body embedded in commentary must still append: {result:?}"
        );
        // The mirrored-equality drop still holds: a fallback that ends the
        // accumulated text at a message boundary lands exactly once.
        assert_eq!(result.matches("검증이 끝나면").count(), 1, "{result:?}");

        // r4 P3 — an INDENTED mirrored body is still "already mirrored": the
        // boundary check tolerates horizontal whitespace after the newline.
        let body = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"상태 보고.\n\n  VERDICT: CLEAN"}]}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":"VERDICT: CLEAN"}}"#,
            "\n",
        );
        let (messages, _elapsed) = run_tail_with_options(
            body,
            Duration::from_secs(30),
            Some(Duration::from_secs(60)),
            true,
        );
        let Some(StreamMessage::Done { result, .. }) = messages.last() else {
            panic!("turn must finalize with Done, got {messages:?}");
        };
        assert_eq!(
            result.matches("VERDICT: CLEAN").count(),
            1,
            "indented mirrored suffix must drop, not double: {result:?}"
        );
    }

    /// Promotes `fallback` over `messages` and returns the final text plus the
    /// handoff log lines it emitted.
    fn promote_with_logs(streamed: bool, messages: &[&str], fallback: &str) -> (String, String) {
        #[derive(Clone, Default)]
        struct Logs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl Write for Logs {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let logs = Logs::default();
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || writer.clone())
            .finish();
        let mut state = RolloutParseState {
            saw_assistant_text: streamed,
            task_complete_fallback_text: Some(fallback.to_string()),
            ..Default::default()
        };
        for message in messages {
            state.push_message_text(message);
        }
        crate::logging::test_capture::pin_callsite_interest();
        tracing::subscriber::with_default(subscriber, || {
            promote_task_complete_fallback_text(&mut state)
        });
        let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
        (state.final_text, logs)
    }

    #[test]
    fn task_complete_body_matching_only_the_last_message_lands_once() {
        let (text, logs) = promote_with_logs(true, &["[C]", "[T]"], "[H]\n[T]");
        assert_eq!(
            text, "[C]\n\n[H]\n[T]",
            "a body superseding the tail replaces it"
        );
        assert!(!logs.contains("WARN"), "{logs:?}");
        let (text, logs) = promote_with_logs(true, &["[C]", "\u{a0}[T]"], "\u{a0}[T]");
        assert_eq!(
            text, "[C]\n\n\u{a0}[T]",
            "a mirror led by NBSP is still a mirror"
        );
        assert!(logs.is_empty(), "{logs:?}");
    }
}

#[cfg(all(test, unix))]
mod startup_dialog_tests;
