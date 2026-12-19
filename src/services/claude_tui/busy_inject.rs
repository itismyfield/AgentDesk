#[cfg(unix)]
mod epoch;
mod receipt;
mod submit;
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
pub(crate) mod screen;
#[cfg(test)]
mod screen_tests;
pub(super) mod stash;

pub use crate::services::session_host::BusyTarget;
use crate::services::session_host::TmuxHost;
use crate::services::tui_input::human_frame::history;
use std::io::{BufRead, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::services::platform::tmux::pane_dead_is_live;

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

#[cfg(unix)]
pub fn lost(pane: &BusyTarget) -> Screen {
    if TmuxHost.busy_gone(pane) {
        Screen::Gone
    } else {
        Screen::Unknown
    }
}

pub use screen::modal;

/// The composer's whole text when it reads without loss, for matching a recorded frame.
pub(crate) fn typed_body(capture: &str) -> Option<String> {
    screen::typed_body(capture)
}

pub(crate) use screen::{ModalScan, interrupt_footer};

pub use screen::Screen;

/// Whether Enter would submit on the pane now, by the owned entry's own screen read.
#[cfg(unix)]
pub fn screen_submits(pane: &BusyTarget) -> Screen {
    match before_paste_by(pane, true) {
        Ok(_) => Screen::Ready,
        Err(Veto::PaneUnavailable) => lost(pane),
        Err(_) => Screen::Blocked,
    }
}

pub(super) fn capture_live(pane: &BusyTarget) -> Result<Option<String>, Veto> {
    if TmuxHost
        .busy_property(pane, "#{pane_dead}")
        .is_none_or(|output| !pane_dead_is_live(&output))
    {
        return Err(Veto::PaneUnavailable);
    }
    Ok(TmuxHost.busy_capture(pane, Some(CAPTURE_SCROLLBACK)))
}

fn before_paste_by(pane: &BusyTarget, screen_proven: bool) -> Result<(), Veto> {
    #[cfg(unix)]
    if epoch::observe(pane.session()).is_err() {
        return Err(Veto::PaneUnavailable);
    }
    let capture = capture_live(pane)?;
    if capture.as_deref().is_some_and(modal) {
        return Err(Veto::Modal);
    }
    if screen_proven
        && TmuxHost
            .busy_property(pane, "#{pane_in_mode}")
            .is_some_and(|mode| mode.trim() == "1")
    {
        return Err(Veto::CopyMode);
    }
    Ok(())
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
    pane: &BusyTarget,
    request: &Request<'_>,
    text: &str,
    timing: &Timing,
    policy: Policy,
) -> Report {
    use super::host_input::{InputRefusal, InputRun, StopCause};
    use crate::services::tui_input::submission::Refusal;

    super::guarded_outcome::receipt(request.session, text);
    let report = (|| {
        if let Err(veto) = before_paste_by(pane, policy.screen_proven) {
            return Report::not_sent(veto);
        }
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
            super::guarded_outcome::begin,
        );
        let report = Report {
            outcome,
            sent: (outcome == Outcome::Injected).then(|| Sent {
                offset,
                text: text.to_string(),
            }),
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

#[cfg(all(any(test, feature = "test-support"), unix))]
pub const FAKE_TUI: &str = r#"#!/bin/sh
d='@D@'
echo "$*" >> "$d/log"
cursor() {
  if [ -f "$d/chip" ]; then
    wc -m < "$d/chip" | tr -d ' ' > "$d/cursor_x"; echo 0 > "$d/cursor_y"
  else
    tail -n 1 "$d/composer" | wc -m | tr -d ' ' > "$d/cursor_x"
    wc -l < "$d/composer" | tr -d ' ' > "$d/cursor_y"
  fi
}
enter() {
  if [ ! -s "$d/composer" ]; then
    if [ -s "$d/placeholder" ] && ! grep -q 'esc to interrupt' "$d/head"; then
      { cat "$d/placeholder"; echo; } >> "$d/suggested"
    fi
    return 0
  fi
  rec='@T@'; [ ! -f "$d/late" ] || rec="$d/late.rec"; [ ! -f "$d/mute" ] || rec=/dev/null
  awk 'BEGIN { printf "{\"type\":\"queue-operation\",\"operation\":\"enqueue\",\"content\":\"" }
    { gsub(/"/, "\""); gsub(/\t/, "\\t"); printf "%s%s", (NR > 1 ? "\\n" : ""), $0 } END { print "\"}" }' "$d/composer" >> "$rec"
  : > "$d/composer"
  rm -f "$d/chip"
}
paste() {
  cat "$d/buffer" >> "$d/composer"
  if [ -f "$d/fold" ]; then
    lines=$(wc -l < "$d/buffer" | tr -d ' ')
    if [ "$lines" = 0 ]; then printf '[Pasted text #1]' > "$d/chip"
    else printf '[Pasted text #1 +%s lines]' "$lines" > "$d/chip"; fi
  fi
}
apply() {
  [ "$1" != Enter ] || [ ! -f "$d/human.before-Enter" ] || . "$d/human.before-Enter"
  echo "$1" >> "$d/applied"
  drop=$(cat "$d/drop.$1" 2>/dev/null || echo 0)
  if [ "$drop" -gt 0 ]; then echo $((drop - 1)) > "$d/drop.$1"
  else case "$1" in Enter) enter ;; paste) paste ;; esac; fi
  cursor
  [ "$1" != paste ] || [ ! -f "$d/human.after-paste" ] || . "$d/human.after-paste"
  [ ! -f "$d/lost.$1" ] || exit 1
}
attach() { echo 1 > "$d/attached"; echo "$1" > "$d/last"; }
detach() { echo 0 > "$d/attached"; }
type_text() { printf '%s' "$1" >> "$d/composer"; [ ! -f "$d/chip" ] || printf '%s' "$1" >> "$d/chip"; cursor; }
render() {
  cat "$d/head"
  if [ -f "$d/status" ]; then cat "$d/status"
  elif [ -f "$d/effortrow" ]; then cat "$d/effortrow"; else echo; fi
  cat "$d/border"
  if [ -s "$d/composer" ]; then
    if [ -f "$d/chip" ]; then printf '%s%s\n' "$(cat "$d/prompt")" "$(cat "$d/chip")"
    else awk -v p="$(cat "$d/prompt")" 'NR==1{print p $0; next} {print ($0 == "" ? "" : "  " $0)}' "$d/composer"; fi
  elif [ -s "$d/placeholder" ] && ! grep -q 'esc to interrupt' "$d/head"; then
    printf '%s\033[2m%s\033[0m\n' "$(cat "$d/prompt")" "$(cat "$d/placeholder")"
  else cat "$d/prompt"; echo; fi
  cat "$d/border" "$d/footer"
}
case "$2" in
display-message) for last do :; done; case "$last" in '#{pane_dead}') printf ' 0 \n' ;; '#{pane_in_mode}') [ ! -f "$d/fail.mode" ] || exit 1; cat "$d/in_mode" 2>/dev/null || echo 0 ;; *) echo "$(cat "$d/attached"),$(cat "$d/last"),$(cat "$d/width"),$(cat "$d/height")" ;; esac ;;
capture-pane)
  n=$(($(cat "$d/cap.n" 2>/dev/null || echo 0) + 1)); echo $n > "$d/cap.n"
  [ ! -f "$d/late.rec" ] || { cat "$d/late.rec" >> '@T@'; rm "$d/late.rec"; }
  [ -f "$d/fail.cap.$n" ] && exit 1
  if [ -f "$d/barrier" ] && grep -qx Enter "$d/applied" 2>/dev/null; then
    rm "$d/barrier"; : > "$d/reached"; i=0
    while [ ! -f "$d/go" ] && [ $i -lt 300 ]; do sleep 0.01; i=$((i+1)); done
  fi
  case " $* " in *" -e "*) render ;; *) render | sed "s/$(printf '\033')\[[0-9;]*m//g" ;; esac
  case " $* " in *agentdesk-busy-inject-cursor*)
    echo "agentdesk-busy-inject-cursor $(cat "$d/cursor_x" 2>/dev/null || echo 0),$(cat "$d/cursor_y" 2>/dev/null || echo 0)" ;;
  esac
  [ -f "$d/human.$n" ] && . "$d/human.$n"
  ;;
load-buffer) for last do :; done; cp "$last" "$d/buffer"; printf '%s\n' "${4#agentdesk-busy-inject-}" > "$d/nonce" ;;
if-shell)
  a=$(cat "$d/attached"); l=$(cat "$d/last"); ok=1
  expected=$(printf '%s' "$6" | sed -n 's/.*session_attached},\([0-9]*\)}.*/\1/p')
  [ -z "$expected" ] || [ "$a" = "$expected" ] || ok=0
  case "$6" in *session_last_attached*)
    g0=$(printf '%s' "$6" | sed 's/.*session_last_attached},\([0-9]*\)}.*/\1/')
    [ "$l" = "$g0" ] || ok=0 ;;
  esac
  case "$6" in *pane_width*)
    w=$(printf '%s' "$6" | sed -n 's/.*pane_width},\([0-9]*\)}.*/\1/p')
    h=$(printf '%s' "$6" | sed -n 's/.*pane_height},\([0-9]*\)}.*/\1/p')
    [ "$(cat "$d/width")" = "$w" ] && [ "$(cat "$d/height")" = "$h" ] || ok=0 ;;
  esac
  case "$6" in *cursor_x*)
    x=$(printf '%s' "$6" | sed -n 's/.*cursor_x},\([0-9]*\)}.*/\1/p')
    y=$(printf '%s' "$6" | sed -n 's/.*cursor_y},\([0-9]*\)}.*/\1/p')
    [ "$(cat "$d/cursor_x" 2>/dev/null || echo 0)" = "$x" ] && [ "$(cat "$d/cursor_y" 2>/dev/null || echo 0)" = "$y" ] || ok=0 ;;
  esac
  [ "$ok" = 1 ] || { echo "agentdesk-busy-inject-vetoed $a $l"; exit 0; }
  set -- $7; eval "key=\${$#}"; [ "$1" = paste-buffer ] && key=paste
  apply "$key" ;;
paste-buffer) apply paste ;;
send-keys) for last do :; done; apply "$last" ;;
esac
exit 0
"#;
