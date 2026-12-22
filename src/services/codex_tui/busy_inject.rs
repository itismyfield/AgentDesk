//! Pastes one external human input into a running Codex composer with one Enter.
//! Native steer or queue admission succeeds locally; later receipts identify the receiving turn.

mod rollout;
pub mod screen;

use std::path::Path;

use crate::services::claude_tui::busy_inject::frame;
use crate::services::claude_tui::owner_input;
pub(crate) use rollout::user_input;
pub use rollout::{
    NativeEnd, TurnVerdict, read_latest_turn, read_native_end, read_turn, read_turn_detail,
    submitted,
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

pub(crate) fn admit(capture: &str, owned: bool) -> Result<(), Veto> {
    if crate::services::codex_tui::input::modal::startup_modal(capture).is_some() {
        return Err(Veto::Modal);
    }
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

pub(crate) fn turn(request: &Request<'_>) -> Result<(), Veto> {
    if owner_input::active()
        && crate::services::tui_input::human_frame::history::v2::scoped_source()
            .is_some_and(|source| source.is_err())
    {
        return Err(Veto::TranscriptUnavailable);
    }
    match read_turn(request.rollout) {
        Some(TurnVerdict::NotBusy) => Err(Veto::NotBusy),
        Some(TurnVerdict::KnownModelTurn(turn))
            if !request.target_turn.trim().is_empty() && turn != request.target_turn =>
        {
            Err(Veto::TurnChanged)
        }
        Some(_) if owner_input::active() => Ok(()),
        Some(TurnVerdict::KnownModelTurn(turn)) if turn == request.target_turn => Ok(()),
        Some(TurnVerdict::KnownModelTurn(_)) => Err(Veto::TurnChanged),
        Some(TurnVerdict::NonSteerable(_)) => Err(Veto::NotSteerable),
        Some(TurnVerdict::Unknown) => Err(Veto::TurnUnknown),
        None => Err(Veto::TranscriptUnavailable),
    }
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
