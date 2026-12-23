use super::super::input::PromptReadinessKind;
use super::{CHANGED, Expiry, Proof, Unproven, ledger, observe};
use crate::services::provider::{CancelToken, cancel_requested};
use std::path::Path;
use std::time::{Duration, Instant};

/// Why a wait ended without a proof; `unproven` when no later look can supply one.
#[derive(Debug)]
pub(crate) struct Stopped {
    pub(crate) error: String,
    pub(crate) unproven: Option<Unproven>,
}
const TIMEOUT: &str = "timeout waiting for claude tui current Idle/SessionStart evidence";

impl From<String> for Stopped {
    fn from(error: String) -> Self {
        Self {
            error,
            unproven: None,
        }
    }
}

/// A budget that ends on a transcript that only moved runs again in short, counted windows.
pub(crate) fn prepare(
    session: &str,
    path: Option<&Path>,
    cancel: Option<&CancelToken>,
    budget: Duration,
    readiness: PromptReadinessKind,
) -> Result<Proof, Stopped> {
    let mut watched = super::watched(session, path);
    let mut deadline = Instant::now() + budget;
    let mut dialogs = super::dialog::DialogWait::new(readiness);
    loop {
        if cancel_requested(cancel) {
            return Err(String::from(super::super::input::PROMPT_READY_CANCELLED_ERROR).into());
        }
        if let Some(refused) = crate::services::claude_tui::submission_fence::refusal() {
            return Err(refused.to_string().into());
        }
        let revision = ledger().revision;
        let dialog_pending = dialogs.poll(session, cancel)?;
        let proof = || {
            if readiness == PromptReadinessKind::LocalControl {
                super::observe_restored(session, path)
            } else {
                observe(session, path)
            }
        };
        if !dialog_pending && let Some(proof) = proof() {
            return Ok(proof);
        }
        if Instant::now() >= deadline {
            let unproven = match watched.expired() {
                Expiry::Requiet => {
                    deadline = Instant::now() + budget.min(super::WINDOW);
                    continue;
                }
                Expiry::Unproven(end) => Some(end),
                Expiry::Waits(_) => None,
            };
            return Err(Stopped {
                unproven,
                ..TIMEOUT.to_string().into()
            });
        }
        let state = ledger();
        if state.revision != revision {
            continue;
        }
        let _wait = CHANGED
            .wait_timeout(
                state,
                Duration::from_millis(100).min(deadline.saturating_duration_since(Instant::now())),
            )
            .unwrap_or_else(|e| e.into_inner());
    }
}
