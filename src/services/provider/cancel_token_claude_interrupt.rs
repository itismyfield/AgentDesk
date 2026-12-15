//! Session-level Claude turn-interrupt ownership.

use super::cancel_token_cleanup::authority::{self, KillAuthorization, SessionKillGuard};
use super::{CancelToken, ProviderKind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Observations of this token's Herdr input, not a source or settlement authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HerdrSubmission {
    Unsubmitted,
    Submitted,
    Unknown,
}

pub struct HerdrInterruptState {
    pub owner: crate::db::dispatched_sessions::hosted_execution::HostedOwner,
    pub submission: Mutex<super::herdr_before_start::HerdrInputState>,
    pub user_stop: AtomicBool,
    /// When this turn's stop Escape was confirmed delivered.
    pub stop_sent: std::sync::OnceLock<std::time::Instant>,
    /// The record range the reader ended as stopped before any reply, for admission to re-read.
    pub unanswered_stop: std::sync::OnceLock<(u64, u64)>,
    /// Where this token's own input began; terminal admission reads its turn from here only.
    pub turn_start: std::sync::OnceLock<HerdrTurnStart>,
    /// Whether this turn's reader has seen its own start, and a stop that met the turn unbound.
    pub(crate) own_start: Mutex<OwnStart>,
    #[cfg(any(test, feature = "test-support"))]
    /// The backstop's read of this turn from its own start, resumed poll to poll.
    pub own_turn: Mutex<OwnTurnCursor>,
    #[cfg(not(any(test, feature = "test-support")))]
    /// The backstop's read of this turn from its own start, resumed poll to poll.
    pub(crate) own_turn: Mutex<OwnTurnCursor>,
    /// The token's turn; a saved start names it so a successor turn never reuses it.
    pub(crate) turn_nonce: Option<String>,
    #[cfg(unix)]
    pub recovery_notices: Mutex<std::collections::HashSet<String>>,
    #[cfg(unix)]
    pub exit_logged: AtomicBool,
}

/// Writes a recorded turn start to that turn's durable row; the Discord layer installs it.
pub type TurnStartSink =
    fn(&crate::db::dispatched_sessions::hosted_execution::HostedOwner, &str, &HerdrTurnStart);
static TURN_START_SINK: std::sync::OnceLock<TurnStartSink> = std::sync::OnceLock::new();

pub fn install_turn_start_sink(sink: TurnStartSink) {
    let _ = TURN_START_SINK.set(sink);
}

/// A stop's one late delivery attempt; it holds the token only weakly.
pub type LateStop = Box<dyn Fn() + Send>;

pub(crate) enum OwnStart {
    Unseen(Option<LateStop>),
    /// `progress` is the reader's complete-record end; a kept retry runs once the reader passes `after`.
    /// `turn_id` is the native ID of the start the reader first saw; later reads never replace it.
    Seen {
        progress: u64,
        retry: Option<(LateStop, u64)>,
        turn_id: String,
    },
}

/// The source and offset an executor observed at this token's input, never taken from a frame.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HerdrTurnStart {
    pub execution_nonce: String,
    pub source: std::path::PathBuf,
    /// The source's (dev, ino) at the input; a cold start's transcript does not exist yet.
    pub file: Option<(u64, u64)>,
    pub offset: u64,
    /// Claude's input instant: its turn begins at the first record stamped at or after it.
    pub submitted_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl HerdrInterruptState {
    /// Records the turn start once; a different second start is refused, never overwritten.
    pub fn record_turn_start(&self, start: HerdrTurnStart) -> bool {
        match self.turn_start.set(start) {
            Ok(()) => {
                // Saved before the first key; a failed save holds the row, never the input.
                let sink = TURN_START_SINK.get();
                if let (Some(sink), Some(nonce), Some(start)) =
                    (sink, self.turn_nonce.as_deref(), self.turn_start.get())
                {
                    sink(&self.owner, nonce, start);
                }
                true
            }
            Err(start) => self.turn_start.get() == Some(&start),
        }
    }

    /// A stop Escape confirmed delivered to this turn at `at`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn stop_sent_for_test(&self, at: std::time::Instant) {
        let _ = self.stop_sent.set(at);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn source_observed_for_test(&self, file: (u64, u64)) {
        self.source_observed(file)
    }

    /// The reader opened this turn's source at its first own record; a cold start's file is
    /// pinned to it once, so a later file at the same path is never this turn's.
    pub(crate) fn source_observed(&self, file: (u64, u64)) {
        let (Some(start), Some(nonce)) = (self.turn_start.get(), self.turn_nonce.as_deref()) else {
            return;
        };
        if let (None, Some(sink)) = (start.file, TURN_START_SINK.get()) {
            let pinned = HerdrTurnStart {
                file: Some(file),
                ..start.clone()
            };
            sink(&self.owner, nonce, &pinned);
        }
    }

    /// Keeps `stop` until the reader first sees this turn's own start; `false`, dropping it, when
    /// that was already seen. Only the first armed stop is kept.
    pub fn arm_late_stop(&self, stop: LateStop) -> bool {
        match &mut *self.own_start.lock().unwrap_or_else(|e| e.into_inner()) {
            OwnStart::Unseen(armed) => {
                armed.get_or_insert(stop);
                true
            }
            OwnStart::Seen { .. } => false,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn own_start_observed_for_test(&self, progress: u64, turn_id: &str) {
        self.own_start_observed(progress, turn_id)
    }

    /// The reader saw this turn's own start `turn_id`, records complete up to `progress`: an armed
    /// stop runs once, outside the slot, and a kept retry once the reader passed its record.
    pub(crate) fn own_start_observed(&self, progress: u64, turn_id: &str) {
        let mut slot = self.own_start.lock().unwrap_or_else(|e| e.into_inner());
        let run = match &mut *slot {
            OwnStart::Unseen(armed) => {
                let armed = armed.take();
                *slot = OwnStart::Seen {
                    progress,
                    retry: None,
                    turn_id: turn_id.to_owned(),
                };
                armed
            }
            OwnStart::Seen {
                progress: seen,
                retry,
                ..
            } => {
                *seen = (*seen).max(progress);
                match retry {
                    Some((_, after)) if progress > *after => retry.take().map(|(stop, _)| stop),
                    _ => None,
                }
            }
        };
        drop(slot);
        if let Some(stop) = run {
            stop();
        }
    }

    /// The reader's complete-record end once it has seen this turn's own start.
    pub fn seen_progress(&self) -> Option<u64> {
        match &*self.own_start.lock().unwrap_or_else(|e| e.into_inner()) {
            OwnStart::Seen { progress, .. } => Some(*progress),
            OwnStart::Unseen(_) => None,
        }
    }

    /// The native ID of this turn's start as its reader first saw it.
    pub fn seen_turn_id(&self) -> Option<String> {
        match &*self.own_start.lock().unwrap_or_else(|e| e.into_inner()) {
            OwnStart::Seen { turn_id, .. } => Some(turn_id.clone()),
            OwnStart::Unseen(_) => None,
        }
    }

    /// Keeps one more attempt of a stop that sent nothing for the reader's next record past `after`.
    pub fn retry_late_stop(&self, stop: LateStop, after: u64) {
        if let OwnStart::Seen { retry, .. } =
            &mut *self.own_start.lock().unwrap_or_else(|e| e.into_inner())
        {
            retry.get_or_insert((stop, after));
        }
    }
}

impl HerdrTurnStart {
    /// The start of input to `source` at its current end, read before the input is written.
    pub fn at_end_of(
        execution_nonce: &str,
        source: &std::path::Path,
        submitted_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Self {
        let meta = std::fs::metadata(source).ok();
        Self {
            execution_nonce: execution_nonce.to_owned(),
            source: source.to_owned(),
            file: meta.as_ref().and_then(file_identity),
            offset: meta.map_or(0, |meta| meta.len()),
            submitted_at,
        }
    }

    /// The Codex turn that began at this input: the first record there of any turn must start a
    /// named turn.
    pub fn codex_own_turn(&self) -> Result<CodexOwnTurn, OwnTurnRead> {
        use std::io::{BufRead, Seek};
        let mut file = std::fs::File::open(&self.source).map_err(|_| OwnTurnRead::Unreadable)?;
        let opened = file.metadata().ok();
        if self.file.is_some() && opened.as_ref().and_then(file_identity) != self.file {
            return Err(OwnTurnRead::Foreign);
        }
        file.seek(std::io::SeekFrom::Start(self.offset))
            .map_err(|_| OwnTurnRead::Unreadable)?;
        let mut reader = std::io::BufReader::new(file);
        let (mut line, mut offset, mut own) = (Vec::new(), self.offset, None);
        loop {
            line.clear();
            let read = reader
                .read_until(b'\n', &mut line)
                .map_err(|_| OwnTurnRead::Unreadable)?;
            if read == 0 {
                return Err(OwnTurnRead::NotYet);
            }
            if !line.ends_with(b"\n") {
                return Err(OwnTurnRead::Unreadable);
            }
            own_turn_step(&mut own, &line, offset)?;
            if let Some(turn) = own.take() {
                return Ok(turn);
            }
            offset += read as u64;
        }
    }
}

/// Steps one complete rollout record at `position` of the turn read from its input: `Ok(true)`
/// once that turn ended or another began; any turn's record before its start is `Foreign`.
fn own_turn_step(
    own: &mut Option<CodexOwnTurn>,
    line: &[u8],
    position: u64,
) -> Result<bool, OwnTurnRead> {
    use crate::services::agent_protocol::{codex_payload_turn_id, same_codex_turn};
    let record: serde_json::Value =
        serde_json::from_slice(line).map_err(|_| OwnTurnRead::Unreadable)?;
    let payload = &record["payload"];
    let kind = payload["type"].as_str().unwrap_or("");
    let named = codex_payload_turn_id(payload);
    let Some(turn) = own.as_mut() else {
        match record["type"].as_str() {
            Some("event_msg") if kind == "task_started" => {
                let turn_id = named.ok_or(OwnTurnRead::Foreign)?.to_owned();
                *own = Some(CodexOwnTurn {
                    started_at: position,
                    turn_id,
                    aborted: false,
                });
            }
            Some("event_msg") if matches!(kind, "task_complete" | "turn_aborted") => {
                return Err(OwnTurnRead::Foreign);
            }
            Some("response_item") if codex_turn_content(payload) => {
                return Err(OwnTurnRead::Foreign);
            }
            _ => {}
        }
        return Ok(false);
    };
    let mine = same_codex_turn(Some(&turn.turn_id), named);
    Ok(match kind {
        "turn_aborted" if mine => {
            turn.aborted = true;
            true
        }
        "task_complete" if mine => true,
        "task_started" => !mine,
        _ => false,
    })
}

/// Bytes one backstop poll reads of a held turn; a longer turn is read on at later polls.
pub const OWN_TURN_POLL_BUDGET: u64 = 256 * 1024;

mod own_turn_cursor {
    use super::*;

    /// The backstop's read of a held turn from its own input start.
    #[derive(Default)]
    pub struct OwnTurnCursor {
        /// The identity of the file read and the end of its records consumed; `None` before a read.
        pub(super) at: Option<(Option<(u64, u64)>, u64)>,
        /// An incomplete last line, kept until its newline is written.
        pub(super) partial: Vec<u8>,
        pub(super) own: Option<CodexOwnTurn>,
        /// The read is over: the turn ended or another began, or what followed the input was not it.
        pub(super) over: bool,
        /// Bytes the last poll read.
        #[cfg(any(test, feature = "test-support"))]
        pub polled: u64,
    }
}

#[cfg(not(any(test, feature = "test-support")))]
pub(crate) use own_turn_cursor::OwnTurnCursor;
#[cfg(any(test, feature = "test-support"))]
pub use own_turn_cursor::OwnTurnCursor;

impl OwnTurnCursor {
    /// Reads at most the poll budget past `consumed` and steps each complete record read.
    fn read_on(&mut self, file: std::fs::File, consumed: u64) -> std::io::Result<()> {
        use std::io::{Read, Seek};
        let budget = OWN_TURN_POLL_BUDGET;
        let mut file = file;
        let kept = self.partial.len();
        file.seek(std::io::SeekFrom::Start(consumed + kept as u64))?;
        file.take(budget).read_to_end(&mut self.partial)?;
        #[cfg(any(test, feature = "test-support"))]
        {
            self.polled = (self.partial.len() - kept) as u64;
        }
        let mut used = 0;
        while !self.over
            && let Some(end) = self.partial[used..].iter().position(|byte| *byte == b'\n')
        {
            let line = &self.partial[used..=used + end];
            match own_turn_step(&mut self.own, line, consumed + used as u64) {
                Ok(over) => self.over = over,
                Err(_) => (self.own, self.over) = (None, true),
            }
            used += end + 1;
        }
        self.partial.drain(..used);
        self.at = self.at.map(|(file, _)| (file, consumed + used as u64));
        Ok(())
    }
}

impl HerdrInterruptState {
    /// This turn read from its start in `source`, `OWN_TURN_POLL_BUDGET` bytes a call, once its end
    /// is read; a partial line, a changed file or a turn the reader did not see proves nothing.
    pub fn read_own_codex_turn(
        &self,
        source: &std::path::Path,
        expected: Option<&str>,
    ) -> Option<CodexOwnTurn> {
        let start = self.turn_start.get()?;
        if source != start.source {
            return None;
        }
        let file = std::fs::File::open(source).ok()?;
        let meta = file.metadata().ok()?;
        let identity = file_identity(&meta);
        if start.file.is_some() && identity != start.file {
            return None;
        }
        let mut cursor = self.own_turn.lock().unwrap_or_else(|e| e.into_inner());
        let (read, consumed) = *cursor.at.get_or_insert((identity, start.offset));
        if read != identity || meta.len() < consumed + cursor.partial.len() as u64 {
            // Another file, or this one cut short: the next poll reads again from the start.
            *cursor = OwnTurnCursor::default();
            return None;
        }
        if !cursor.over {
            cursor.read_on(file, consumed).ok()?;
        }
        let other = cursor.own.as_ref().zip(expected);
        if other.is_some_and(|(own, expected)| own.turn_id != expected) {
            // Not the turn the reader saw here: never cached, the next poll reads the start again.
            *cursor = OwnTurnCursor::default();
            return None;
        }
        cursor.over.then(|| cursor.own.clone()).flatten()
    }
}

/// The Codex turn a Herdr input began, as its rollout shows it from that input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexOwnTurn {
    pub started_at: u64,
    pub turn_id: String,
    /// Read through the turn: it ended on its own abort before any other turn began.
    pub aborted: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum OwnTurnRead {
    Unreadable,
    /// No record of any turn follows the input yet.
    NotYet,
    /// Another file, or another turn's record before this turn's start.
    Foreign,
}

/// Assistant text, a tool record or reasoning: content of whichever turn is running.
fn codex_turn_content(payload: &serde_json::Value) -> bool {
    match payload["type"].as_str().unwrap_or("") {
        "message" => payload["role"].as_str() == Some("assistant"),
        "function_call" | "custom_tool_call" | "tool_search_call" | "reasoning" => true,
        "function_call_output" | "custom_tool_call_output" | "tool_search_output" => true,
        _ => false,
    }
}

/// Live Herdr turns by logical session and turn nonce, held weakly, so a synchronous reader finds
/// a held turn's own state; a nonce two live turns share names neither.
static HERDR_TURNS: std::sync::LazyLock<Mutex<HerdrTurns>> =
    std::sync::LazyLock::new(Default::default);

type HerdrTurns =
    std::collections::HashMap<(String, String), Vec<std::sync::Weak<HerdrInterruptState>>>;

/// The interrupt state of Herdr turn `turn_nonce` on `logical`, while that one turn's token lives.
pub fn herdr_turn(logical: &str, turn_nonce: &str) -> Option<Arc<HerdrInterruptState>> {
    let turns = HERDR_TURNS.lock().unwrap_or_else(|e| e.into_inner());
    let key = (logical.to_owned(), turn_nonce.to_owned());
    let live: Vec<_> = turns
        .get(&key)?
        .iter()
        .filter_map(|turn| turn.upgrade())
        .collect();
    drop(turns);
    let [state] = <[_; 1]>::try_from(live).ok()?;
    Some(state)
}

/// Whether a live turn holds this exact index; with `herdr_turn` empty, that means ambiguous.
pub fn herdr_turn_indexed(logical: &str, nonce: &str) -> bool {
    HERDR_TURNS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(logical.to_owned(), nonce.to_owned()))
        .is_some_and(|turns| turns.iter().any(|turn| turn.strong_count() > 0))
}

/// The (dev, ino) of the descriptor a reader opened; `(0, 0)` names none.
pub(crate) fn opened_file_identity(
    source: Option<&crate::services::cluster::stream_relay::SourceFileIdentity>,
) -> (u64, u64) {
    #[cfg(unix)]
    if let Some(crate::services::cluster::stream_relay::SourceFileIdentity::Unix { dev, ino }) =
        source
    {
        return (*dev, *ino);
    }
    let _ = source;
    (0, 0)
}

#[cfg(unix)]
fn file_identity(meta: &std::fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn file_identity(_: &std::fs::Metadata) -> Option<(u64, u64)> {
    None
}

impl CancelToken {
    pub fn turn_nonce(&self) -> Option<&str> {
        self.turn_nonce.as_deref()
    }

    /// [`Self::try_prepare_herdr_interrupt`] for a test turn that must take its state.
    #[cfg(any(test, feature = "test-support"))]
    pub fn prepare_herdr_interrupt(
        &self,
        provider: ProviderKind,
        owner: &crate::db::dispatched_sessions::hosted_execution::HostedOwner,
    ) -> Arc<HerdrInterruptState> {
        let state = self.try_prepare_herdr_interrupt(provider, owner);
        state.expect("a test turn takes its Herdr stop state")
    }

    /// Install observation before input; only Herdr executors use this slot. `None`, installing
    /// nothing, once a cancel landed first or when the slot holds another owner's turn.
    pub fn try_prepare_herdr_interrupt(
        &self,
        provider: ProviderKind,
        owner: &crate::db::dispatched_sessions::hosted_execution::HostedOwner,
    ) -> Option<Arc<HerdrInterruptState>> {
        let mut slot = self
            .herdr_interrupt
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(state) = slot.as_ref() {
            return (state.owner == *owner).then(|| state.clone());
        }
        // A stop decided under this slot before it held a state cancelled a turn that wrote nothing.
        let cancelled = self.cancelled.load(Ordering::Acquire);
        if cancelled {
            return None;
        }
        let state = Arc::new(HerdrInterruptState {
            owner: owner.clone(),
            submission: Mutex::new(super::herdr_before_start::HerdrInputState::default()),
            user_stop: AtomicBool::new(false),
            stop_sent: std::sync::OnceLock::new(),
            unanswered_stop: std::sync::OnceLock::new(),
            turn_start: std::sync::OnceLock::new(),
            own_start: Mutex::new(OwnStart::Unseen(None)),
            own_turn: Mutex::new(OwnTurnCursor::default()),
            turn_nonce: self.turn_nonce().map(str::to_owned),
            #[cfg(unix)]
            recovery_notices: Mutex::default(),
            #[cfg(unix)]
            exit_logged: AtomicBool::new(false),
        });
        self.bind_interrupt_session(provider, &owner.logical_key);
        if let Some(nonce) = self.turn_nonce() {
            let mut turns = HERDR_TURNS.lock().unwrap_or_else(|e| e.into_inner());
            turns.retain(|_, live| {
                live.retain(|turn| turn.strong_count() > 0);
                !live.is_empty()
            });
            let key = (owner.logical_key.clone(), nonce.to_owned());
            turns.entry(key).or_default().push(Arc::downgrade(&state));
        }
        *slot = Some(state.clone());
        Some(state)
    }

    pub fn herdr_interrupt_state(&self) -> Option<Arc<HerdrInterruptState>> {
        self.herdr_interrupt
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// A guarded channel stop's cancel, decided once under the token's Herdr slot and handed back as
/// is: a later change to the token never turns one outcome into another.
#[derive(Clone)]
pub enum StopCancel {
    /// The token was not the channel's turn: nothing was published.
    NotCurrent,
    /// The token was already cancelling: nothing was published.
    AlreadyStopping(Arc<CancelToken>),
    /// This stop published the cancel.
    Published(Arc<CancelToken>),
    /// The turn's Herdr state was installed first: nothing was published, the stop takes the
    /// turn's intent path.
    Herdr(Arc<CancelToken>),
}

impl StopCancel {
    /// The mailbox's cancel of its current `token`, under the slot lock a Herdr prepare takes;
    /// without settlement it is the existing guarded cancel and takes no slot.
    pub fn decide(token: Option<Arc<CancelToken>>, reason: String) -> Self {
        let Some(token) = token else {
            return Self::NotCurrent;
        };
        let Ok(native_admission) = token.native_stop.admit() else {
            return Self::NotCurrent;
        };
        let settled = herdr_stop_settlement_available();
        let slot = settled.then(|| {
            token
                .herdr_interrupt
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        });
        if token.cancelled.load(Ordering::Relaxed) {
            return Self::AlreadyStopping(token.clone());
        }
        if slot.as_ref().is_some_and(|slot| slot.is_some()) {
            return Self::Herdr(token.clone());
        }
        #[cfg(test)]
        run_decide_hook();
        token.publish_cancel(reason);
        #[cfg(test)]
        run_publish_hook();
        drop(slot);
        drop(native_admission);
        Self::Published(token)
    }
}

/// Test seam between a stop's slot judgement and its publish: the decide thread's hook observes
/// the window a concurrent prepare must not enter.
#[cfg(test)]
fn run_decide_hook() {
    DECIDE_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow().as_ref() {
            hook();
        }
    });
}

/// Test seam between a stop's publish and its slot release: the hook observes the published
/// cancel while the slot is still held.
#[cfg(test)]
fn run_publish_hook() {
    PUBLISH_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow().as_ref() {
            hook();
        }
    });
}

/// Settlement runs wherever Herdr hosts turns; a test override can only switch it off.
pub fn herdr_stop_settlement_available() -> bool {
    #[cfg(all(any(test, feature = "test-support"), unix))]
    if !HERDR_SETTLEMENT_OVERRIDE.with(|value| value.get()) {
        return false;
    }
    cfg!(unix)
}

/// A requested switch cannot enable Escape before provider-terminal settlement exists.
pub fn herdr_cancel_enabled() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(enabled) = HERDR_CANCEL_OVERRIDE.with(|value| value.get()) {
        return enabled && herdr_stop_settlement_available();
    }
    let enabled = cfg!(unix)
        && crate::config_live_reload::current()
            .and_then(|config| config.runtime.herdr_cancel_enabled)
            .unwrap_or(false);
    if enabled && !herdr_stop_settlement_available() {
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if !LOGGED.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                event = "herdr_stop_settlement_unavailable",
                "herdr stop settlement not available; Escape disabled"
            );
        }
        return false;
    }
    enabled
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static HERDR_CANCEL_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    #[cfg(unix)]
    pub static HERDR_SETTLEMENT_OVERRIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

#[cfg(test)]
thread_local! {
    static DECIDE_HOOK: std::cell::RefCell<Option<Box<dyn Fn()>>> = const { std::cell::RefCell::new(None) };
    static PUBLISH_HOOK: std::cell::RefCell<Option<Box<dyn Fn()>>> = const { std::cell::RefCell::new(None) };
}

pub struct ClaudeInterruptDeliveryGuard<'a> {
    token: &'a CancelToken,
    _session: SessionKillGuard,
}

impl ClaudeInterruptDeliveryGuard<'_> {
    pub fn commit_success<R, E>(self, outcome: Result<R, E>) -> Result<R, E> {
        if outcome.is_ok() {
            // The claim owner is the only caller that can hold this generation
            // guard. Commit with a plain store while the session lock is still
            // held, so no rollback/reclaim can interleave after provider I/O.
            self.token
                .claude_interrupt_claim
                .store(2, Ordering::Release);
            self.token.clear_claude_interrupt_submit_pending();
        }
        outcome
    }
}

pub(crate) fn submit_claude_wrapper_followup<Write>(
    token: Option<&CancelToken>,
    tmux_session_name: &str,
    write: Write,
) -> Result<(), String>
where
    Write: FnOnce() -> Result<(), String>,
{
    if let Some(token) = token {
        token.bind_claude_tmux_session(tmux_session_name);
    }
    write()?;
    if let Some(token) = token {
        token.mark_claude_interrupt_submit_pending();
    }
    Ok(())
}

pub(crate) fn observe_claude_wrapper_followup<R, Read>(
    token: Option<&CancelToken>,
    read: Read,
) -> Result<R, String>
where
    Read: FnOnce() -> Result<R, String>,
{
    let result = read();
    if let Some(token) = token {
        token.clear_claude_interrupt_submit_pending();
    }
    result
}

impl CancelToken {
    /// Publish this turn before its Claude pane can become reachable.
    ///
    /// The registry is monotonic per session: delayed recovery/rebind callers may
    /// refresh their token-local tmux name, but cannot replace a newer turn.
    pub fn bind_claude_tmux_session(&self, tmux_session_name: &str) {
        self.bind_interrupt_session(ProviderKind::Claude, tmux_session_name);
    }

    /// Publish the provider's generation before its pane receives input.
    pub(crate) fn bind_interrupt_session(&self, provider: ProviderKind, tmux_session_name: &str) {
        let tmux_session_name = tmux_session_name.trim();
        if tmux_session_name.is_empty() {
            return;
        }
        let Some(binding) = authority::publish(
            provider,
            tmux_session_name,
            self.claude_interrupt_generation,
        ) else {
            return;
        };
        *self
            .tmux_binding
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(binding);
    }

    /// Acquire the session-level generation fence for provider delivery.
    ///
    /// The returned guard holds the registry lock through the caller's provider
    /// write and synchronous claim commit. A newer turn cannot publish its
    /// generation between the check and the write.
    pub fn lock_current_claude_interrupt_session(
        &self,
        tmux_session_name: &str,
    ) -> Option<ClaudeInterruptDeliveryGuard<'_>> {
        self.lock_current_interrupt_session(ProviderKind::Claude, tmux_session_name)
    }

    /// Keep the provider-specific current generation held through write and claim commit.
    pub fn lock_current_interrupt_session(
        &self,
        provider: ProviderKind,
        tmux_session_name: &str,
    ) -> Option<ClaudeInterruptDeliveryGuard<'_>> {
        let binding = self
            .tmux_binding
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let matches_requested_name = match binding.as_ref() {
            Some(authority::TmuxBinding::Published { key, .. }) => {
                *key == authority::SessionKey::new(provider, tmux_session_name.trim())
            }
            _ => false,
        };
        if !matches_requested_name {
            return None;
        }
        match authority::authorize(binding.as_ref()) {
            KillAuthorization::Current(session) => Some(ClaudeInterruptDeliveryGuard {
                token: self,
                _session: session,
            }),
            KillAuthorization::Unregistered | KillAuthorization::Stale { .. } => None,
        }
    }

    /// Store a tmux name without publishing a managed generation slot.
    pub fn bind_unmanaged_session_name(&self, tmux_session_name: &str) {
        let tmux_session_name = tmux_session_name.trim();
        if tmux_session_name.is_empty() {
            return;
        }
        *self
            .tmux_binding
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(
            super::cancel_token_cleanup::authority::TmuxBinding::NameOnly {
                name: tmux_session_name.to_string(),
            },
        );
    }

    pub fn tmux_session_name(&self) -> Option<String> {
        self.tmux_binding
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .map(|binding| binding.name().to_string())
    }

    /// Record that a wrapper accepted this turn before JSONL confirms it.
    pub fn mark_claude_interrupt_submit_pending(&self) {
        self.claude_interrupt_submit_pending
            .store(true, Ordering::Release);
    }

    pub fn claude_interrupt_submit_pending(&self) -> bool {
        self.claude_interrupt_submit_pending.load(Ordering::Acquire)
    }

    /// Clear the handoff window once delivery commits or turn observation ends.
    pub(crate) fn clear_claude_interrupt_submit_pending(&self) {
        self.claude_interrupt_submit_pending
            .store(false, Ordering::Release);
    }

    /// Reserve the Claude interrupt-delivery right for this turn.
    pub fn claim_claude_interrupt(&self) -> bool {
        self.claude_interrupt_claim
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Release an undelivered reservation so a later stop can retry this turn.
    pub fn release_claude_interrupt_claim(&self) -> bool {
        self.claude_interrupt_claim
            .compare_exchange(1, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub fn claude_interrupt_generation(&self) -> u64 {
        self.claude_interrupt_generation
    }
}

#[cfg(test)]
#[path = "claude_interrupt_tests.rs"]
mod tests;
