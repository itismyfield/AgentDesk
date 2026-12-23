//! A busy Codex turn on a hosted pane: main's Codex busy transaction order on that execution, so
//! one paste and one Enter reach the open model turn, or no key is sent.
use crate::services::claude_tui::host_input::HostedPane;
use crate::services::claude_tui::owner_input;
use crate::services::codex_tui::busy_inject::{
    Ledger, Outcome, Request, TIMING, Unconfirmed, Veto, admit, inject_locked_with, inject_with,
};
use crate::services::codex_tui::host_input::InputRun;
use crate::services::provider::ProviderKind;

/// One paste and one Enter of `request`'s frame into `target`, under the composer lock of the
/// logical session the history and ledger name.
pub fn inject(target: &dyn HostedPane, request: &Request<'_>, ledger: &dyn Ledger) -> Outcome {
    inject_with(request, &TIMING, true, |text| {
        inject_locked_with(
            request,
            text,
            ledger,
            || match target.dialog_screen() {
                Some(screen) => {
                    let capture = screen.ok_or(Veto::PaneUnavailable)?;
                    admit(&capture, owner_input::active())
                }
                None => target.alive().then_some(()).ok_or(Veto::PaneUnavailable),
            },
            || true,
            || {},
            || {
                match target.paste(&ProviderKind::Codex, text) {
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
