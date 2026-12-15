//! Optional C-s, bracketed paste, a fixed settle, and one Enter. No pane is read after a key;
//! `enter` lets the receipt check finish an unreceived paste with the same pinned key.
//! An owner is asked twice: ready before any key, and the payload start just before content.

use super::super::owner_input;
use super::{BusyTarget, Outcome, Timing, Veto, WriteFailure};

pub use crate::services::session_host::KeyOutcome as Key;
use crate::services::session_host::{HostKey, PinnedInput, SubmitPayload, TmuxHost};

#[cfg(unix)]
pub(in crate::services::claude_tui) fn submit(
    pane: &BusyTarget,
    nonce: &str,
    text: &str,
    timing: &Timing,
    stash: bool,
) -> Outcome {
    submit_with_start(pane, nonce, text, timing, stash, || {})
}

#[cfg(unix)]
pub(in crate::services::claude_tui) fn submit_control(
    pane: &BusyTarget,
    nonce: &str,
    text: &str,
    timing: &Timing,
    control: &super::super::input::compact::TmuxControl<'_>,
) -> Outcome {
    submit_with_keys(
        pane,
        nonce,
        text,
        timing,
        false,
        || {},
        |input| {
            if !control.current() {
                return None;
            }
            let result = TmuxHost
                .busy_input(
                    pane,
                    SubmitPayload::PinnedControl {
                        input,
                        pin: control.pin(),
                    },
                )
                .into_key();
            (!matches!(result, Key::Held)).then_some(result)
        },
    )
}

pub(in crate::services::claude_tui) fn submit_with_start(
    pane: &BusyTarget,
    nonce: &str,
    text: &str,
    timing: &Timing,
    stash: bool,
    on_first_key: impl FnOnce(),
) -> Outcome {
    submit_with_keys(pane, nonce, text, timing, stash, on_first_key, |input| {
        Some(key(pane, input))
    })
}

fn submit_with_keys(
    pane: &BusyTarget,
    nonce: &str,
    text: &str,
    timing: &Timing,
    stash: bool,
    on_first_key: impl FnOnce(),
    send_key: impl Fn(PinnedInput<'_>) -> Option<Key>,
) -> Outcome {
    let session = pane.session();
    if crate::services::tui_input::writer_lease::admits("tmux", session).is_err() {
        return Outcome::NotSent(Veto::LockContended);
    }
    let buffer = format!("agentdesk-busy-inject-{nonce}");
    if !TmuxHost.load_busy_text(pane, &buffer, text) {
        return load_failed();
    }
    let outcome = (|| {
        // A refused owner leaves no key: a changed target and a refused lease stay apart from a
        // failed load-buffer.
        match owner_input::ready_payload() {
            Ok(()) => {}
            Err(
                owner_input::ReadyRefusal::Target(_) | owner_input::ReadyRefusal::PaneUnobserved,
            ) => {
                return Outcome::NotSent(Veto::PaneUnavailable);
            }
            Err(owner_input::ReadyRefusal::Lease(_)) => {
                return Outcome::NotSent(Veto::LockContended);
            }
        }
        // A stop that took the writer token's first-key gate leaves the pane without a key.
        if !crate::services::claude_tui::guarded_outcome::first_key() {
            return Outcome::NotSent(Veto::LockContended);
        }
        on_first_key();
        if stash {
            owner_input::keyed();
            if !TmuxHost
                .busy_input(pane, SubmitPayload::Keys(&[HostKey::CtrlS]))
                .into_output()
                .is_ok_and(|output| output.status.success())
            {
                return Outcome::Failed(WriteFailure::Stash);
            }
        }
        // After C-s the draft sits in the stash, so a refused start is a stash failure.
        if owner_input::start_payload().is_err() {
            return if stash {
                Outcome::Failed(WriteFailure::Stash)
            } else {
                Outcome::NotSent(Veto::LockContended)
            };
        }
        owner_input::keyed();
        match send_key(PinnedInput::Paste { buffer: &buffer }) {
            Some(Key::Applied) => {}
            None => return Outcome::NotSent(Veto::PaneUnavailable),
            Some(Key::Held) if stash => return Outcome::Failed(WriteFailure::Stash),
            Some(Key::Held | Key::Failed) => return Outcome::Failed(WriteFailure::Paste),
        }
        std::thread::sleep(timing.settle);
        match send_key(PinnedInput::Enter) {
            Some(Key::Applied) => Outcome::Injected,
            // The text may sit in the composer: a refused or failed Enter is never not-sent.
            _ => Outcome::Failed(WriteFailure::Enter),
        }
    })();
    if outcome != Outcome::Injected {
        TmuxHost.discard_busy_buffer(pane, &buffer);
    }
    outcome
}

/// One Enter, pinned like the submit's own keys; whether the server applied it.
pub(in crate::services::claude_tui) fn enter(pane: &BusyTarget) -> bool {
    matches!(key(pane, PinnedInput::Enter), Key::Applied)
}

fn load_failed() -> Outcome {
    owner_input::load_failed();
    Outcome::NotSent(Veto::LoadFailed)
}

pub(crate) fn key(pane: &BusyTarget, input: PinnedInput<'_>) -> Key {
    TmuxHost
        .busy_input(
            pane,
            SubmitPayload::Pinned {
                input,
                codex: false,
            },
        )
        .into_key()
}

#[cfg(all(test, unix))]
#[path = "stash_owner_tests.rs"]
mod owner_tests;
