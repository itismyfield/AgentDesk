//! Pastes one external human input into a hosted Claude TUI composer; nothing here enqueues.
//! One pre-paste capture chooses an optional stash; a short settle precedes one Enter, and
//! `confirm` settles the result from the transcript.

#[cfg(unix)]
mod epoch;
mod ownership;
pub use ownership::{
    ComposerOwner, composer_owner, composer_owner_in_session, composer_unreadable, draft_sighting,
    draft_sighting_in_session,
};
mod receipt;
mod submit;
#[cfg(test)]
pub(crate) use submit::inject;
#[cfg(unix)]
pub use submit::inject_owned;
pub use submit::{inject_report, inject_report_any_turn};

#[derive(Clone, Copy)]
enum TurnGate {
    BusyOnly,
    AnyTurn,
}

/// Who answers the turn the input reaches, set apart from whether it may be pasted at all.
#[derive(Clone, Copy)]
enum Answer {
    /// A pending Discord prompt is recorded, so the caller's own reader answers it.
    Declared,
    /// Nothing is declared: the transcript row the input produces decides the answerer.
    FromRow,
}

/// How one entry pastes: its turn gate, its answer declaration and whether a screen that cannot
/// be read, or one in copy mode, holds the input instead of pasting blind.
#[derive(Clone, Copy)]
struct Policy {
    gate: TurnGate,
    answer: Answer,
    screen_proven: bool,
}

impl Policy {
    const BUSY_ONLY: Self = Self {
        gate: TurnGate::BusyOnly,
        answer: Answer::FromRow,
        screen_proven: false,
    };
}
pub use receipt::exact as exact_receipt;
pub(crate) use receipt::pasted_inner;
#[cfg(test)]
mod receipt_interleave_tests;
pub(in crate::services::claude_tui) mod screen;
#[cfg(test)]
mod screen_identity_tests;
#[cfg(test)]
mod screen_tests;
pub mod stash;
#[cfg(all(any(test, feature = "test-support"), unix))]
mod stash_tests;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use stash_tests::{FAKE_TUI as FAKE_STASH_TUI, StashChannelGuard};

use crate::services::{session_host, tui_input::human_frame::history};
use std::io::{BufRead, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

use crate::services::platform::tmux::pane_dead_is_live;
use crate::services::tui_input::bounded_tmux::BoundedTmuxError;

/// Larger inputs are refused before any tmux call.
pub const MAX_INPUT_BYTES: usize = 64 * 1024;
const CAPTURE_SCROLLBACK: &str = "-80";

/// Why nothing reached the pane; the caller may queue the input instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Veto {
    InvalidInput,
    LockContended,
    PaneUnavailable,
    Modal,
    NotBusy,
    TranscriptUnavailable,
    LoadFailed,
    /// The pane is in copy mode, where Enter copies instead of submitting.
    CopyMode,
}

/// An actual tmux write failed; no observation failure can produce this result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteFailure {
    Stash,
    Paste,
    Enter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The paste and Enter were sent; only `confirm` reads whether Claude received them.
    Injected,
    NotSent(Veto),
    Failed(WriteFailure),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub outcome: Outcome,
    /// What `confirm` checks once the paste and Enter were sent.
    sent: Option<Sent>,
    /// The owned entry pasted over a composer whose text it could not prove parked.
    pub draft_unproven: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Sent {
    offset: u64,
    text: String,
}

impl Report {
    fn not_sent(veto: Veto) -> Self {
        Self {
            outcome: Outcome::NotSent(veto),
            sent: None,
            draft_unproven: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiptError {
    ContaminatedSubmit,
    NotObserved,
}

impl ReceiptError {
    pub fn reason(self) -> &'static str {
        match self {
            Self::ContaminatedSubmit => "contaminated_submit",
            Self::NotObserved => "not_observed",
        }
    }
}

pub struct Timing {
    pub lock_retries: &'static [Duration],
    pub settle: Duration,
    pub confirm_window: Duration,
    pub confirm_poll: Duration,
}

pub const TIMING: Timing = Timing {
    lock_retries: &[
        Duration::ZERO,
        Duration::from_millis(80),
        Duration::from_millis(160),
    ],
    settle: Duration::from_millis(200),
    confirm_window: Duration::from_secs(3),
    confirm_poll: Duration::from_millis(250),
};

pub struct Request<'a> {
    pub session: &'a str,
    pub transcript: &'a Path,
    pub source: &'a str,
    pub author: &'a str,
    /// The author's name as Discord shows it.
    pub name: &'a str,
    pub nonce: &'a str,
    pub text: &'a str,
}

/// A fresh 8-hex nonce that names this input in the transcript.
pub fn fresh_nonce() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..8].to_string()
}

/// The header line keeps the first character off `/`, `!` and `#` and names the person.
pub use crate::services::tui_input::human_frame::plain_inject as frame;

pub(super) fn transcript_submission(
    path: &Path,
    offset: u64,
    nonce: &str,
    expected: &str,
) -> Option<bool> {
    let handle = same_file::Handle::from_path(path).ok()?;
    let mut file = handle.as_file();
    if file.metadata().ok()?.len() < offset || !history::registered(nonce, path, expected) {
        return None;
    }
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut reader = std::io::BufReader::new(file);
    let mut line = Vec::new();
    let mut position = offset;
    while reader
        .read_until(b'\n', &mut line)
        .is_ok_and(|read| read > 0)
    {
        let start = position;
        position += line.len() as u64;
        if line.ends_with(b"\n")
            && let Ok(record) = serde_json::from_slice::<serde_json::Value>(&line)
            && let Some((text, has_nontext)) = human_input_text(&record)
            && text.contains(expected)
        {
            if !same_file::Handle::from_path(path).is_ok_and(|current| current == handle) {
                return None;
            }
            if !has_nontext && receipt::exact(&text, expected) {
                let kind = match record.get("type").and_then(|v| v.as_str()) {
                    Some("queue-operation") => "enqueue",
                    Some("attachment") => "command",
                    _ => "user",
                };
                let row = record.get("uuid").and_then(|v| v.as_str()).or_else(|| {
                    record
                        .pointer("/attachment/source_uuid")
                        .and_then(|v| v.as_str())
                });
                if let Some(confirmed) = history::receipt(nonce, path, start, kind, row, expected) {
                    return Some(confirmed);
                }
            } else if (receipt::exact(text.trim(), expected.trim()) || !history::known(&text))
                && receipt::take_mixed(path, nonce, &text)
            {
                return Some(false);
            }
        }
        line.clear();
    }
    None
}

/// Text and non-text presence in an enqueue, queued command or non-meta user prompt.
/// Extra non-text blocks prevent an exact frame receipt even when its text matches.
fn human_input_text(record: &serde_json::Value) -> Option<(String, bool)> {
    if record.get("isSidechain").and_then(|v| v.as_bool()) == Some(true) {
        return None;
    }
    let text_of = |value: &serde_json::Value| -> Option<(String, bool)> {
        match value {
            serde_json::Value::String(text) => Some((text.clone(), false)),
            serde_json::Value::Array(blocks) => Some((
                blocks
                    .iter()
                    .filter(|block| block.get("type").and_then(|t| t.as_str()) == Some("text"))
                    .filter_map(|block| block.get("text").and_then(|t| t.as_str()))
                    .collect::<Vec<_>>()
                    .join("\n"),
                blocks
                    .iter()
                    .any(|block| block.get("type").and_then(|t| t.as_str()) != Some("text")),
            )),
            _ => None,
        }
    };
    match record.get("type")?.as_str()? {
        "queue-operation" if record.get("operation")?.as_str()? == "enqueue" => {
            text_of(record.get("content")?)
        }
        "attachment" => {
            let attachment = record.get("attachment")?;
            if attachment.get("type")?.as_str()? != "queued_command" {
                return None;
            }
            if attachment
                .get("commandMode")
                .and_then(|mode| mode.as_str())
                .is_some_and(|mode| mode != "prompt")
            {
                return None;
            }
            text_of(attachment.get("prompt")?)
        }
        "user" if record.get("isMeta").and_then(|v| v.as_bool()) != Some(true) => {
            text_of(record.get("message")?.get("content")?)
        }
        _ => None,
    }
}

/// Bounded tmux calls against one session; the program is injectable for tests.
#[derive(Clone)]
pub struct Pane {
    program: PathBuf,
    target: String,
}

impl Pane {
    pub fn with_program(session: &str, program: PathBuf) -> Result<Self, String> {
        crate::services::platform::tmux::session_identity::require_managed_with_program(
            session,
            &program,
            Duration::from_secs(3),
        )?;
        Ok(Self {
            program,
            target: format!("={session}:"),
        })
    }

    /// The `={session}:` target every command names.
    pub(crate) fn target(&self) -> &str {
        &self.target
    }

    fn run(&self, args: &[&str]) -> Result<Output, BoundedTmuxError> {
        session_host::TmuxHost.run_busy(&self.program, &self.target, args)
    }

    pub(crate) fn input(
        &self,
        payload: session_host::SubmitPayload<'_>,
    ) -> session_host::SubmitOutcome {
        session_host::TmuxHost.busy_input(&self.program, &self.target, payload)
    }

    pub fn input_ok(&self, payload: session_host::SubmitPayload<'_>) -> Option<String> {
        Self::successful_text(self.input(payload).into_output().ok()?)
    }

    fn successful_text(output: Output) -> Option<String> {
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    }

    pub(crate) fn first_key(&self) -> bool {
        session_host::TmuxHost.first_key()
    }

    pub fn ok(&self, args: &[&str]) -> Option<String> {
        Self::successful_text(self.run(args).ok()?)
    }

    /// `Gone` only on tmux's own word that the pane died or its session is missing.
    #[cfg(unix)]
    pub fn lost(&self) -> Screen {
        use crate::services::platform::tmux::classify_has_session_output;
        use crate::services::session_host::SessionPresence;
        let dead = self.ok(&["display-message", "-p", "-t", &self.target, "#{pane_dead}"]);
        if dead.as_deref().map(str::trim) == Some("1") {
            return Screen::Gone;
        }
        match self.run(&["has-session", "-t", &self.target]) {
            Ok(out) if classify_has_session_output(&out) == SessionPresence::Missing => {
                Screen::Gone
            }
            _ => Screen::Unknown,
        }
    }

    pub(crate) fn capture(&self) -> Option<String> {
        self.ok(&[
            "capture-pane",
            "-p",
            "-e",
            "-t",
            self.target(),
            "-S",
            CAPTURE_SCROLLBACK,
        ])
    }
}

pub fn modal(capture: &str) -> bool {
    screen::modal(capture)
}

/// An empty composer with no stash, read without the footer.
pub fn empty_without_stash(capture: &str) -> bool {
    screen::empty_without_stash(capture)
}

/// The composer's whole text when it reads without loss, for matching a recorded frame.
pub fn typed_body(capture: &str) -> Option<String> {
    screen::typed_body(capture)
}

pub(crate) use screen::interrupt_footer;

/// One read of a held pane by the owned entry's own screen check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// Enter would submit now.
    Ready,
    /// The screen still refuses keys.
    Blocked,
    /// The pane's active turn was verified and a start must wait for its end.
    ActiveTurn,
    /// tmux reports the pane dead or its session missing.
    Gone,
    /// A read failed; it proves neither a submit nor the pane's end.
    Unknown,
}

/// Whether Enter would submit on the pane now, by the owned entry's own screen read.
#[cfg(unix)]
pub fn screen_submits(pane: &Pane) -> Screen {
    match before_paste_by(pane, None, true) {
        Ok(_) => Screen::Ready,
        Err(Veto::PaneUnavailable) => pane.lost(),
        Err(_) => Screen::Blocked,
    }
}

/// Which draft one capture lets C-s park; `None` parks nothing.
type Park = Option<fn(&str) -> bool>;

/// The one rule for a visible draft: a listed channel parks it with C-s, any other channel
/// pastes behind it.
fn listed(stash_allowed: bool) -> Park {
    stash_allowed.then_some(screen::parkable)
}

/// What the screen allows before a paste: whether C-s parks a draft, and whether the owned entry
/// saw composer text it can neither park nor prove empty.
struct Seen {
    park: bool,
    unproven: bool,
}

fn before_paste_by(pane: &Pane, park: Park, screen_proven: bool) -> Result<Seen, Veto> {
    #[cfg(unix)]
    if epoch::observe(pane.target().trim_start_matches('=').trim_end_matches(':')).is_err() {
        return Err(Veto::PaneUnavailable);
    }
    if pane
        .ok(&["display-message", "-p", "-t", pane.target(), "#{pane_dead}"])
        .is_none_or(|output| !pane_dead_is_live(&output))
    {
        return Err(Veto::PaneUnavailable);
    }
    let capture = pane.capture();
    if capture.as_deref().is_some_and(modal) {
        return Err(Veto::Modal);
    }
    if screen_proven {
        let at = [
            "display-message",
            "-p",
            "-t",
            pane.target(),
            "#{pane_in_mode}",
        ];
        if pane.ok(&at).is_some_and(|mode| mode.trim() == "1") {
            return Err(Veto::CopyMode);
        }
    }
    let park = park
        .zip(capture.as_deref())
        .is_some_and(|(park, capture)| park(capture));
    let unproven =
        screen_proven && !park && capture.as_deref().is_none_or(ownership::draft_unproven);
    Ok(Seen { park, unproven })
}

/// Channel ids whose panes may take the stash path, comma-separated and read once; unset is none.
pub(crate) const STASH_CHANNELS_ENV: &str = "ADK_BUSY_INJECT_STASH_CHANNELS";

fn stash_channels_configured() -> &'static [u64] {
    static CHANNELS: std::sync::OnceLock<Vec<u64>> = std::sync::OnceLock::new();
    let raw = || std::env::var(STASH_CHANNELS_ENV).ok();
    CHANNELS.get_or_init(|| stash_channels(raw().as_deref()))
}

#[cfg(unix)]
pub fn stash_enabled(channel: Option<u64>) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if !stash_tests::USE_PRODUCTION_CHANNELS.get() {
        return stash_channel_listed(channel, &stash_tests::configured_channels());
    }
    stash_channel_listed(channel, stash_channels_configured())
}

fn stash_channels(raw: Option<&str>) -> Vec<u64> {
    let ids = raw.unwrap_or_default().split(',');
    ids.filter_map(|id| id.trim().parse().ok()).collect()
}

/// Only the channel the caller resolved for this input counts; without one nothing is stashed.
fn stash_channel_listed(channel: Option<u64>, listed: &[u64]) -> bool {
    channel.is_some_and(|channel| listed.contains(&channel))
}

/// Runs `attempt` at each offset from the first try until one returns a value.
pub(crate) fn at_offsets<T>(
    offsets: &[Duration],
    elapsed: impl Fn() -> Duration,
    mut sleep: impl FnMut(Duration),
    mut attempt: impl FnMut() -> Option<T>,
) -> Option<T> {
    for offset in offsets {
        sleep(offset.saturating_sub(elapsed()));
        if let Some(value) = attempt() {
            return Some(value);
        }
    }
    None
}

fn inject_locked(
    pane: &Pane,
    request: &Request<'_>,
    text: &str,
    timing: &Timing,
    park: Park,
    policy: Policy,
) -> Report {
    use super::host_input::{InputRefusal, InputRun, StopCause};
    use crate::services::tui_input::submission::Refusal;

    super::guarded_outcome::receipt(request.session, text);
    let report = (|| {
        let Seen { park, unproven } = match before_paste_by(pane, park, policy.screen_proven) {
            Ok(seen) => seen,
            Err(veto) => return Report::not_sent(veto),
        };
        if matches!(policy.gate, TurnGate::BusyOnly)
            && !crate::services::tui_turn_state::observe_claude_jsonl_turn_state(request.transcript)
                .is_busy()
        {
            return Report::not_sent(Veto::NotBusy);
        }
        let Ok(offset) = std::fs::metadata(request.transcript).map(|meta| meta.len()) else {
            return Report::not_sent(Veto::TranscriptUnavailable);
        };
        if let Err(error) = history::register(
            ("claude", request.session, request.nonce, request.author),
            request.transcript,
            offset,
            text,
        ) {
            tracing::warn!(%error, "busy frame ledger registration failed");
            return Report::not_sent(Veto::LoadFailed);
        }
        let outcome = stash::submit_with_start(
            pane,
            request.nonce,
            text,
            timing,
            park,
            super::guarded_outcome::begin,
        );
        let report = Report {
            outcome,
            sent: (outcome == Outcome::Injected).then(|| Sent {
                offset,
                text: text.to_string(),
            }),
            draft_unproven: unproven && !matches!(outcome, Outcome::NotSent(_)),
        };
        if matches!(report.outcome, Outcome::NotSent(_)) {
            history::withdraw(request.nonce, request.transcript);
        }
        report
    })();
    let result = match report.outcome {
        Outcome::Injected => InputRun::Applied,
        Outcome::NotSent(_) => {
            InputRun::Refused(InputRefusal::Composer(Refusal::CaptureUnavailable))
        }
        Outcome::Failed(error) => InputRun::Indeterminate {
            confirmed: 0,
            cause: StopCause::Send(format!("busy input write failed: {error:?}")),
        },
    };
    super::guarded_outcome::finish(&result);
    report
}

/// Checks the transcript once for a sent paste, within the receipt window.
pub fn confirm(
    request: &Request<'_>,
    report: &Report,
    timing: &Timing,
) -> Result<(), ReceiptError> {
    let sent = report.sent.as_ref().ok_or(ReceiptError::NotObserved)?;
    confirm_sent(request, sent.offset, &sent.text, timing)
}

pub(crate) fn confirm_sent(
    request: &Request<'_>,
    offset: u64,
    frame: &str,
    timing: &Timing,
) -> Result<(), ReceiptError> {
    await_receipt(
        (request.transcript, offset, request.nonce, frame),
        Instant::now() + timing.confirm_window,
        timing.confirm_poll,
    )
}

/// Polls the transcript after `offset` until `deadline` for the submission carrying `nonce`:
/// only the exact `text`, bare or in one paste block, is a receipt; another body is contaminated.
pub fn await_receipt(
    (transcript, offset, nonce, text): (&Path, u64, &str, &str),
    deadline: Instant,
    poll: Duration,
) -> Result<(), ReceiptError> {
    // Only a scan that ends inside the window confirms; later evidence stays NotObserved.
    loop {
        if Instant::now() >= deadline {
            return Err(ReceiptError::NotObserved);
        }
        if let Some(exact) = transcript_submission(transcript, offset, nonce, text)
            && Instant::now() < deadline
        {
            return if exact {
                Ok(())
            } else {
                Err(ReceiptError::ContaminatedSubmit)
            };
        }
        let left = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(poll.min(left));
    }
}
