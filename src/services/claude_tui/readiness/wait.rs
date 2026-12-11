use super::super::input::{PreparationHold, PromptReadinessKind};
use super::watched::{ConfirmedTurn, Watched};
use super::{CHANGED, Expiry, Proof, Unproven, ledger, observe};
use crate::services::provider::{CancelToken, cancel_requested};
use std::path::Path;
use std::time::{Duration, Instant};

/// Why a wait ended without a proof; `unproven` when no later look can supply one.
#[derive(Debug)]
pub(crate) struct Stopped {
    pub(crate) error: String,
    pub(crate) unproven: Option<Unproven>,
    pub(crate) turn: Option<ConfirmedTurn>,
}
const TIMEOUT: &str =
    "timeout waiting for claude tui current Idle/SessionStart evidence and empty composer";

impl From<String> for Stopped {
    fn from(error: String) -> Self {
        Self {
            error,
            unproven: None,
            turn: None,
        }
    }
}

impl Stopped {
    fn at_owner_deadline(watched: &mut Watched) -> Self {
        match watched.expired(|| None) {
            Expiry::ConfirmedTurn(turn) => Self::waiting_for_turn(turn),
            _ => PreparationHold::OWNER_READINESS_DEADLINE.to_string().into(),
        }
    }

    fn waiting_for_turn(turn: ConfirmedTurn) -> Self {
        Self {
            turn: Some(turn),
            ..TIMEOUT.to_string().into()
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
    #[cfg(unix)]
    let mut observe_first = super::super::owner_input::scope_pre_key_hold_enabled();
    #[cfg(not(unix))]
    let mut observe_first = false;
    let owner_deadline = (readiness == PromptReadinessKind::ProvenWarmFollowup)
        .then(super::super::owner_input::readiness_deadline)
        .flatten();
    let bounded = |window| owner_deadline.map_or(window, |due| due.min(window));
    let mut watched = super::watched(session, path);
    let mut deadline = bounded(Instant::now() + budget);
    let mut dialogs = super::dialog::DialogWait::new(readiness);
    loop {
        if cancel_requested(cancel) {
            return Err(String::from(super::super::input::PROMPT_READY_CANCELLED_ERROR).into());
        }
        if let Some(refused) = crate::services::claude_tui::submission_fence::refusal() {
            return Err(refused.to_string().into());
        }
        if !std::mem::take(&mut observe_first)
            && owner_deadline.is_some_and(|due| Instant::now() >= due)
        {
            return Err(Stopped::at_owner_deadline(&mut watched));
        }
        let revision = ledger().revision;
        let dialog_pending = dialogs.poll(session, cancel)?;
        if !dialog_pending && let Some(proof) = observe(session, path) {
            return Ok(proof);
        }
        if Instant::now() >= deadline {
            if owner_deadline.is_some_and(|due| Instant::now() >= due) {
                return Err(Stopped::at_owner_deadline(&mut watched));
            }
            let unproven =
                match watched.expired(|| super::super::host_input::observe_draft(session)) {
                    Expiry::Requiet => {
                        deadline = bounded(Instant::now() + budget.min(super::WINDOW));
                        continue;
                    }
                    Expiry::Unproven(end) => Some(end),
                    Expiry::ConfirmedTurn(turn) => return Err(Stopped::waiting_for_turn(turn)),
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
