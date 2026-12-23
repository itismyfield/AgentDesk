//! Pastes one external human input into a running Codex composer with one Enter.
//! Native steer or queue admission succeeds locally; later receipts identify the receiving turn.

#[cfg(all(test, unix))]
mod inject_tests;
mod rollout;
pub mod screen;

use std::path::Path;
use std::time::Instant;

use crate::services::claude_tui::busy_inject::frame;
use crate::services::claude_tui::owner_input;
use crate::services::session_host::{BusyTarget, SubmitPayload, TmuxHost};
pub(crate) use rollout::user_input;
pub use rollout::{
    NativeEnd, TurnVerdict, read_latest_turn, read_native_end, read_turn, read_turn_detail,
    records_activity, submitted,
};

/// Why nothing reached the pane; the caller may queue the input instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Veto {
    InvalidInput,
    LockContended,
    PaneUnavailable,
    Modal,
    NotSteerable,
    NotBusy,
    TurnUnknown,
    /// The rollout's open model turn is not the one the caller resolved.
    TurnChanged,
    TranscriptUnavailable,
    LoadFailed,
    /// The injected-input ledger is full for this session.
    LedgerFull,
    AmbiguousIdenticalPending,
}

/// A paste was attempted, so the input may sit in the composer or be submitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unconfirmed {
    PasteFailed,
    EnterFailed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    NotSent(Veto),
    /// The paste and one Enter succeeded locally; the rollout is diagnostic only.
    Injected,
    Unconfirmed(Unconfirmed),
}

pub use crate::services::tui_input::busy_inject::{TIMING, Timing};
pub struct Request<'a> {
    pub session: &'a str,
    pub rollout: &'a Path,
    pub source: &'a str,
    pub author: &'a str,
    /// The author's name as Discord shows it.
    pub name: &'a str,
    pub nonce: &'a str,
    pub text: &'a str,
    /// The observed model turn; empty when an owned delivery could not identify one.
    pub target_turn: &'a str,
}

/// Where the observers learn that a nonce is ours before its record can reach them.
pub trait Ledger {
    /// Records the nonce before the paste; false refuses the paste.
    fn register(&self) -> bool;
    /// Drops the record of a paste that never ran.
    fn withdraw(&self);
    fn message_id(&self) -> Option<u64> {
        None
    }
    fn admitted(&self) {}
}

/// Tries the composer lock a bounded number of times, then injects under it.
pub fn inject(
    pane: &BusyTarget,
    request: &Request<'_>,
    ledger: &dyn Ledger,
    timing: &Timing,
) -> Outcome {
    use crate::services::tui_input::busy_inject::tmux_names;
    let started = Instant::now();
    let outcome = inject_with(
        request,
        timing,
        tmux_names(request.session, request.nonce),
        |text| {
            let held = Instant::now();
            let outcome = inject_locked(pane, request, text, ledger, timing);
            tracing::debug!(
                lock_held_micros = held.elapsed().as_micros() as u64,
                "Codex composer lock held"
            );
            outcome
        },
    );
    tracing::debug!(
        elapsed_micros = started.elapsed().as_micros() as u64,
        "Codex composer mutation elapsed"
    );
    outcome
}
pub(crate) fn inject_with(
    request: &Request<'_>,
    timing: &Timing,
    valid: bool,
    body: impl Fn(&str) -> Outcome,
) -> Outcome {
    use crate::services::tui_input::busy_inject::validate_and_lock;
    let text = frame(
        request.source,
        request.author,
        request.name,
        request.nonce,
        request.text,
    );
    let text = text.as_str();
    validate_and_lock(
        text,
        (request.nonce, request.text),
        timing,
        valid && (owner_input::active() || !request.target_turn.trim().is_empty()),
        Outcome::NotSent(Veto::InvalidInput),
        Outcome::NotSent(Veto::LockContended),
        || super::input::try_with_composer_mutation_lock(request.session, || body(text)),
    )
}
struct ComposerProof {
    identity: (String, u32),
    geometry: (usize, usize),
    capture: String,
}

pub fn owned_composer_capture(pane: &BusyTarget) -> Result<String, Veto> {
    composer_proof(pane, true).map(|proof| proof.capture)
}

/// An owner pins identity and rejects copy mode atomically with each payload key.
pub fn key(
    pane: &BusyTarget,
    input: crate::services::session_host::PinnedInput<'_>,
) -> crate::services::session_host::KeyOutcome {
    TmuxHost
        .busy_input(pane, SubmitPayload::Pinned { input, codex: true })
        .into_key()
}

pub(crate) fn admit(capture: &str, owned: bool) -> Result<(), Veto> {
    let veto = if owned {
        if capture.trim().is_empty() {
            return Err(Veto::PaneUnavailable);
        }
        screen::delivery_veto(capture)
    } else {
        screen::read(capture).modal.then_some(Veto::Modal)
    };
    veto.map_or(Ok(()), Err)
}

fn composer_proof(pane: &BusyTarget, owned: bool) -> Result<ComposerProof, Veto> {
    let query = "#{pane_id}|#{pane_pid}|#{pane_width}|#{pane_height}|#{cursor_x}|#{cursor_y}|#{pane_in_mode}";
    let before = TmuxHost
        .busy_property(pane, query)
        .ok_or(Veto::PaneUnavailable)?;
    let capture = TmuxHost
        .busy_capture(pane, None)
        .ok_or(Veto::PaneUnavailable)?;
    let after = TmuxHost
        .busy_property(pane, query)
        .ok_or(Veto::PaneUnavailable)?;
    admit(&capture, owned)?;
    tracing::debug!(
        native_queue = screen::queued(&capture),
        "Codex composer admission"
    );
    let unread = Veto::PaneUnavailable;
    let fields: Vec<_> = after.trim().split('|').collect();
    let [id, pid, width, height, _, _, mode] = fields.as_slice() else {
        return Err(unread);
    };
    let previous: Vec<_> = before.trim().split('|').collect();
    if previous.len() != 7 {
        return Err(unread);
    }
    if *mode != "0" || previous[6] != "0" {
        return Err(Veto::Modal);
    }
    if previous[..4] != fields[..4] {
        return Err(unread);
    }
    let pid = pid
        .parse::<u32>()
        .ok()
        .filter(|pid| *pid > 0)
        .ok_or(unread)?;
    let dimension = |value: &str| {
        if owned {
            value.parse::<u32>().ok().map(|count| count as usize)
        } else {
            value.parse::<usize>().ok()
        }
        .filter(|value| *value > 0)
        .ok_or(unread)
    };
    let (width, height) = (dimension(width)?, dimension(height)?);
    if id.is_empty() {
        return Err(unread);
    }
    Ok(ComposerProof {
        identity: (id.to_string(), pid),
        geometry: (width, height),
        capture,
    })
}

pub(crate) fn turn(request: &Request<'_>) -> Result<(), Veto> {
    if owner_input::active()
        && crate::services::tui_input::human_frame::history::v2::scoped_source()
            .is_some_and(|source| source.is_err())
    {
        return Err(Veto::TranscriptUnavailable);
    }
    match read_turn(request.rollout) {
        Some(_) if owner_input::active() => Ok(()),
        Some(TurnVerdict::KnownModelTurn(turn)) if turn == request.target_turn => Ok(()),
        Some(TurnVerdict::KnownModelTurn(_)) => Err(Veto::TurnChanged),
        Some(TurnVerdict::NonSteerable(_)) => Err(Veto::NotSteerable),
        Some(TurnVerdict::NotBusy) => Err(Veto::NotBusy),
        Some(TurnVerdict::Unknown) => Err(Veto::TurnUnknown),
        None => Err(Veto::TranscriptUnavailable),
    }
}

fn inject_locked(
    pane: &BusyTarget,
    request: &Request<'_>,
    text: &str,
    ledger: &dyn Ledger,
    timing: &Timing,
) -> Outcome {
    let buffer = format!("agentdesk-busy-inject-{}", request.nonce);
    inject_locked_with(
        request,
        text,
        ledger,
        || composer_proof(pane, owner_input::active()).map(|p| (p.identity, p.geometry)),
        || TmuxHost.load_busy_text(pane, &buffer, text),
        || TmuxHost.discard_busy_buffer(pane, &buffer),
        || {
            use crate::services::session_host::KeyOutcome as Key;
            match key(
                pane,
                crate::services::session_host::PinnedInput::Paste { buffer: &buffer },
            ) {
                Key::Applied => {}
                #[cfg(unix)]
                Key::Held if owner_input::active() => {
                    owner_input::first_key_held("pane_moved");
                    return Outcome::NotSent(Veto::PaneUnavailable);
                }
                _ => return Outcome::Unconfirmed(Unconfirmed::PasteFailed),
            }
            std::thread::sleep(timing.settle);
            if !matches!(
                key(pane, crate::services::session_host::PinnedInput::Enter),
                Key::Applied
            ) {
                return Outcome::Unconfirmed(Unconfirmed::EnterFailed);
            }
            Outcome::Injected
        },
    )
    .map(|offset| {
        rollout::observe(request, offset, text, timing);
        Outcome::Injected
    })
    .unwrap_or_else(std::convert::identity)
}
pub(crate) fn inject_locked_with<P: PartialEq>(
    request: &Request<'_>,
    text: &str,
    ledger: &dyn Ledger,
    probe: impl Fn() -> Result<P, Veto>,
    load: impl FnOnce() -> bool,
    drop_buffer: impl Fn(),
    send: impl FnOnce() -> Outcome,
) -> Result<u64, Outcome> {
    let not_sent = |veto| Err(Outcome::NotSent(veto));
    let before = probe().map_err(Outcome::NotSent)?;
    let Ok(offset) = std::fs::metadata(request.rollout).map(|meta| meta.len()) else {
        return not_sent(Veto::TranscriptUnavailable);
    };
    if let Err(veto) = turn(request) {
        return not_sent(veto);
    }
    if !load() {
        return not_sent(Veto::LoadFailed);
    }
    if !ledger.register() {
        drop_buffer();
        return not_sent(Veto::LedgerFull);
    }
    if let Err(error) = crate::services::tui_input::human_frame::history::append::register(
        (request.session, request.nonce, request.author),
        request.rollout,
        offset,
        text,
        request.target_turn,
        ledger.message_id(),
        false,
    ) {
        tracing::warn!(%error, "busy frame ledger registration failed");
        ledger.withdraw();
        drop_buffer();
        return not_sent(if error == "identical frame still unconfirmed" {
            Veto::AmbiguousIdenticalPending
        } else {
            Veto::LedgerFull
        });
    }
    let final_veto = turn(request)
        .err()
        .or_else(|| match probe() {
            Ok(current) if current != before => Some(Veto::PaneUnavailable),
            Ok(_) => None,
            Err(veto) => Some(veto),
        })
        .or_else(|| {
            use crate::services::claude_tui::owner_input::{ReadyRefusal, ready_payload};
            match ready_payload() {
                Ok(()) => None,
                Err(ReadyRefusal::Target(_) | ReadyRefusal::PaneUnobserved) => {
                    Some(Veto::PaneUnavailable)
                }
                Err(ReadyRefusal::Lease(_)) => Some(Veto::LockContended),
            }
        });
    if let Some(veto) = final_veto {
        drop_buffer();
        ledger.withdraw();
        crate::services::tui_input::human_frame::history::withdraw(request.nonce, request.rollout);
        return not_sent(veto);
    }
    use crate::services::tui_input::human_frame::history::append::{self, Admission};
    if append::mark(request.nonce, request.rollout, Admission::EffectPossible).is_err() {
        ledger.withdraw();
        crate::services::tui_input::human_frame::history::withdraw(request.nonce, request.rollout);
        drop_buffer();
        return not_sent(Veto::LedgerFull);
    }
    if crate::services::claude_tui::owner_input::start_payload().is_err() {
        ledger.withdraw();
        crate::services::tui_input::human_frame::history::withdraw(request.nonce, request.rollout);
        drop_buffer();
        return not_sent(Veto::LockContended);
    }
    crate::services::claude_tui::owner_input::keyed();
    match send() {
        Outcome::NotSent(veto) => {
            ledger.withdraw();
            crate::services::tui_input::human_frame::history::withdraw(
                request.nonce,
                request.rollout,
            );
            drop_buffer();
            return not_sent(veto);
        }
        Outcome::Unconfirmed(reason) => {
            let _ = append::mark(request.nonce, request.rollout, Admission::Uncertain);
            return Err(Outcome::Unconfirmed(reason));
        }
        Outcome::Injected => {}
    }
    if append::mark(request.nonce, request.rollout, Admission::Admitted).is_ok() {
        ledger.admitted();
    } else {
        tracing::warn!(
            nonce = request.nonce,
            "Codex admission retained without durable confirmation"
        );
    }
    Ok(offset)
}
/// Native completion is receipt evidence; later response aliases cannot mint ownership.
pub(crate) fn observe_native_record(
    path: &Path,
    start: u64,
    json: &serde_json::Value,
) -> Option<crate::services::tui_input::human_frame::history::append::Receipt> {
    let receipt = crate::services::tui_input::human_frame::history::append::bind_record_at(
        path, start, json,
    )?;
    observe_receipt(&receipt);
    Some(receipt)
}

pub fn observe_native_file(
    file: &std::fs::File,
    start: u64,
    json: &serde_json::Value,
) -> Option<crate::services::tui_input::human_frame::history::append::Receipt> {
    let receipt = crate::services::tui_input::human_frame::history::append::bind_open_record(
        file, start, json,
    )?;
    observe_receipt(&receipt);
    Some(receipt)
}

fn observe_receipt(receipt: &crate::services::tui_input::human_frame::history::append::Receipt) {
    crate::services::tui_prompt_dedupe::observe_codex_prompt_in_turn_at(
        &receipt.session,
        &receipt.prompt,
        Some(&receipt.row),
        receipt.native_turn.as_deref(),
        chrono::Utc::now(),
    );
}
