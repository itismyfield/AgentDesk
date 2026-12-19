use super::super::owner_input;
use super::{BusyTarget, Outcome, Timing, Veto, WriteFailure};

use crate::services::session_host::{KeyOutcome, PinnedInput, SubmitPayload, TmuxHost};

#[cfg(unix)]
pub(in crate::services::claude_tui) fn submit(
    pane: &BusyTarget,
    nonce: &str,
    text: &str,
    timing: &Timing,
) -> Outcome {
    submit_with_start(pane, nonce, text, timing, || {})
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
            (!matches!(result, KeyOutcome::Held)).then_some(result)
        },
    )
}

pub(in crate::services::claude_tui) fn submit_with_start(
    pane: &BusyTarget,
    nonce: &str,
    text: &str,
    timing: &Timing,
    on_first_key: impl FnOnce(),
) -> Outcome {
    submit_with_keys(pane, nonce, text, timing, on_first_key, |input| {
        Some(key(pane, input))
    })
}

fn submit_with_keys(
    pane: &BusyTarget,
    nonce: &str,
    text: &str,
    timing: &Timing,
    on_first_key: impl FnOnce(),
    send_key: impl Fn(PinnedInput<'_>) -> Option<KeyOutcome>,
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
        if !crate::services::claude_tui::guarded_outcome::first_key() {
            return Outcome::NotSent(Veto::LockContended);
        }
        on_first_key();
        if owner_input::start_payload().is_err() {
            return Outcome::NotSent(Veto::LockContended);
        }
        owner_input::keyed();
        match send_key(PinnedInput::Paste { buffer: &buffer }) {
            Some(KeyOutcome::Applied) => {}
            None => return Outcome::NotSent(Veto::PaneUnavailable),
            Some(KeyOutcome::Held | KeyOutcome::Failed) => {
                return Outcome::Failed(WriteFailure::Paste);
            }
        }
        std::thread::sleep(timing.settle);
        match send_key(PinnedInput::Enter) {
            Some(KeyOutcome::Applied) => Outcome::Injected,
            _ => Outcome::Failed(WriteFailure::Enter),
        }
    })();
    if outcome != Outcome::Injected {
        TmuxHost.discard_busy_buffer(pane, &buffer);
    }
    outcome
}

pub(in crate::services::claude_tui) fn enter(pane: &BusyTarget) -> bool {
    matches!(key(pane, PinnedInput::Enter), KeyOutcome::Applied)
}

fn load_failed() -> Outcome {
    owner_input::load_failed();
    Outcome::NotSent(Veto::LoadFailed)
}

pub(crate) fn key(pane: &BusyTarget, input: PinnedInput<'_>) -> KeyOutcome {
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
