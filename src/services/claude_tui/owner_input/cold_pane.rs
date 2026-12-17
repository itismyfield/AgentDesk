use super::{Scope, current, epoch, observe_pin, record_preparation_watch};
use crate::services::claude_tui::{
    busy_inject::Screen,
    guarded_outcome::{self, SubmissionError},
    host_input::{InputRefusal, InputRun},
    input::{EffectPhase, PreparationHold},
};
use crate::services::tui_input::{submission_tmux::guarded::PaneIdentity, target_epoch::LiveEpoch};
use std::{cell::Cell, sync::atomic::Ordering};

thread_local! { static FIRST_PROMPT: Cell<bool> = const { Cell::new(false) }; }

/// The tmux cold adapter checks identity even if readiness or composer admission would exit
/// before reaching the first-key gate.
pub(crate) fn with_first_prompt<R>(
    session: &str,
    submit: impl FnOnce() -> Result<R, SubmissionError>,
) -> Result<R, SubmissionError> {
    let Some(scope) = current()
        .filter(|scope| scope.target["host"] == "tmux" && scope.target["owner"] == session)
    else {
        return submit();
    };
    if epoch().is_none() {
        let mismatch =
            || SubmissionError::Guarded(InputRun::Refused(InputRefusal::IdentityMismatch));
        let Some(pin) = PaneIdentity::observe(session) else {
            return Err(hold(&scope).map_or_else(mismatch, SubmissionError::Held));
        };
        observe_pin(session, &pin).map_err(|_| {
            super::vetoed("cold pane identity mismatch");
            mismatch()
        })?;
    }
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            FIRST_PROMPT.set(self.0);
        }
    }
    let _restore = Restore(FIRST_PROMPT.replace(true));
    submit()
}

pub(super) fn first_key_unobserved(scope: &Scope) {
    if FIRST_PROMPT.get() {
        // Startup dialog Enter and the stash writer use legacy errors. The scoped preparation
        // capture carries this hold through either adapter, including its no-key evidence.
        let _ = hold(scope);
    }
}

fn hold(scope: &Scope) -> Option<PreparationHold> {
    if scope.keyed.load(Ordering::SeqCst) || scope.allowed.load(Ordering::SeqCst) {
        return None;
    }
    let context = LiveEpoch::authority(&scope.provider, &scope.target).ok()?;
    let (session, target, provider, pinned) = (
        context.tmux_session,
        scope.target.clone(),
        scope.provider.clone(),
        epoch(),
    );
    let hold = PreparationHold {
        target: session.clone(),
        reason: PreparationHold::COLD_PANE_UNOBSERVED,
        phase: EffectPhase::BeforePayload,
        detail: "pane identity unavailable".into(),
        modal: false,
        unproven: None,
        confirmed_turn: false,
    };
    guarded_outcome::preparation_held(&hold);
    scope.cold_pane_held.store(true, Ordering::SeqCst);
    record_preparation_watch(Box::new(move || {
        if LiveEpoch::authority(&provider, &target).is_err() {
            return Screen::Gone;
        }
        let Some(pin) = PaneIdentity::observe(&session) else {
            return Screen::Unknown;
        };
        match LiveEpoch::observe(&provider, &target, &pin) {
            Ok(live) if pinned.as_ref().is_none_or(|old| *old == live.record()) => Screen::Ready,
            _ => Screen::Gone,
        }
    }));
    Some(hold)
}
