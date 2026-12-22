//! A busy Codex turn on a Herdr pane: main's Codex busy transaction order on the execution's gate,
//! so one paste and one Enter reach the open model turn, or no key is sent.
use crate::services::claude_tui::{busy_inject::Screen, owner_input};
use crate::services::codex_tui::busy_inject::{
    Ledger, Outcome, Request, TIMING, Unconfirmed, Veto, admit, inject_locked_with, inject_with,
    screen,
};
use crate::services::codex_tui::host_input::InputRun;
use crate::services::codex_tui::input::TuiInputAction;
use crate::services::session_host::HerdrTarget;

pub fn composer_probe(target: HerdrTarget) -> impl FnMut() -> Screen + Send + 'static {
    move || match target.capture_ansi(-80) {
        Some(capture) if screen::delivery_veto(&capture).is_none() => Screen::Ready,
        Some(_) => Screen::Blocked,
        None => Screen::Unknown,
    }
}

/// One paste and one Enter of `request`'s frame through `target`'s gate, under the composer lock
/// of the logical session the history and ledger name.
pub fn inject(target: &HerdrTarget, request: &Request<'_>, ledger: &dyn Ledger) -> Outcome {
    inject_with(request, &TIMING, true, |text| {
        inject_locked_with(
            request,
            text,
            ledger,
            || {
                let capture = target.capture_ansi(-80).ok_or(Veto::PaneUnavailable)?;
                admit(&capture, owner_input::active())
            },
            || true,
            || {},
            || {
                let plan = [
                    TuiInputAction::PasteBuffer(text.into()),
                    TuiInputAction::Enter,
                ];
                let run = crate::services::codex_tui::host_input::run_herdr(target, &plan, None);
                match run.run {
                    InputRun::Applied => {}
                    InputRun::Refused(_) => {
                        owner_input::first_key_held("herdr_gate_refused");
                        return Outcome::NotSent(Veto::PaneUnavailable);
                    }
                    InputRun::Indeterminate { confirmed: 0, .. }
                    | InputRun::Cancelled { confirmed: 0 } => {
                        return Outcome::Unconfirmed(Unconfirmed::PasteFailed);
                    }
                    _ => return Outcome::Unconfirmed(Unconfirmed::EnterFailed),
                }
                Outcome::Injected
            },
        )
        .map(|_| Outcome::Injected)
        .unwrap_or_else(std::convert::identity)
    })
}
#[cfg(test)]
#[path = "busy_tests.rs"]
mod tests;
