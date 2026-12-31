use crate::domain::provider::ProviderKind;
use crate::services::claude_tui::owner_input;
use crate::services::claude_tui::readiness::WaitCause;
use crate::services::codex_tui::busy_inject::{
    Ledger, Outcome, Request, TIMING, Unconfirmed, Veto, inject_locked_with, inject_with,
};
use crate::services::codex_tui::host_input::{InputRefusal, InputRun};
use crate::services::codex_tui::signal::CodexPane;

pub fn inject(target: &dyn CodexPane, request: &Request<'_>, ledger: &dyn Ledger) -> Outcome {
    inject_with(request, &TIMING, true, |text| {
        inject_locked_with(
            request,
            text,
            ledger,
            || target.admit_text(request.rollout),
            || true,
            || {},
            || {
                match target.paste(&ProviderKind::Codex, text) {
                    InputRun::Applied => {}
                    InputRun::Refused(reason) => {
                        owner_input::first_key_held("hosted_gate_refused");
                        return Outcome::NotSent(match reason {
                            InputRefusal::Waits(WaitCause::Dialog) => Veto::Modal,
                            _ => Veto::PaneUnavailable,
                        });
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
