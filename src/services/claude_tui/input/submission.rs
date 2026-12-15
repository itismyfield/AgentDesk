//! The one Claude TUI submission: a readiness wait where the entry needs one, one pre-paste read,
//! an optional C-s, a bracketed paste, a fixed settle and one Enter. No pane is read after a key.
#[cfg(unix)]
use super::compact::TmuxControl;
use super::*;
#[cfg(unix)]
use crate::services::claude_tui::busy_inject::{self, Outcome, Timing, screen, stash};
#[cfg(unix)]
use crate::services::claude_tui::host_input::{InputRefusal, InputRun, StopCause};
#[cfg(unix)]
use crate::services::claude_tui::{composer_lock, submission_fence};
#[cfg(unix)]
use crate::services::tui_input::submission::Refusal;
#[cfg(unix)]
use crate::services::tui_input::submission_tmux::SubmissionTmux;
#[cfg(unix)]
use crate::services::tui_turn_state::{TuiTurnState, observe_claude_jsonl_turn_state};
#[cfg(not(unix))]
type TmuxControl<'a> = &'a ();

pub(super) fn send(
    session: &str,
    prompt: &str,
    readiness: PromptReadinessKind,
    cancel: Option<&CancelToken>,
) -> Result<(), SubmissionError> {
    send_inner(session, prompt, readiness, cancel, None)
}

pub(super) fn send_inner(
    session: &str,
    prompt: &str,
    readiness: PromptReadinessKind,
    cancel: Option<&CancelToken>,
    control: Option<&TmuxControl<'_>>,
) -> Result<(), SubmissionError> {
    guarded_outcome::capture_preparation(|| {
        // An invalid prompt fails here, before any readiness wait or key.
        let text = payload_text(prompt)?;
        #[cfg(unix)]
        if readiness == PromptReadinessKind::ProvenWarmFollowup
            && !cancel_requested(cancel)
            && busy_inject::BusyTarget::with_program(session, "tmux".into()).is_err()
        {
            let run = InputRun::Refused(InputRefusal::IdentityMismatch);
            guarded_outcome::finish(&run);
            return SubmissionError::from_run(run);
        }
        wait_for_prompt_ready(session, readiness, cancel)
            .map_err(|error| preparation_hold::readiness_failure(session, error))?;
        submit(session, prompt, &text, readiness, cancel, control)
    })
}

fn payload_text(prompt: &str) -> Result<String, String> {
    let actions = plan_prompt_submit(prompt)?;
    let Some((TuiInputAction::Enter, payload)) = actions.split_last() else {
        return Err("claude tui prompt plan does not end with Enter".into());
    };
    payload
        .iter()
        .map(|action| match action {
            TuiInputAction::Literal(text) | TuiInputAction::PasteBuffer(text) => Ok(text.as_str()),
            _ => Err("claude tui prompt plan holds a non-text key".to_string()),
        })
        .collect()
}

/// A managed attempt claims its durable fence before the first key; any other caller only meets
/// the thread's fence, if one is installed.
#[cfg(unix)]
fn submit(
    session: &str,
    prompt: &str,
    text: &str,
    readiness: PromptReadinessKind,
    cancel: Option<&CancelToken>,
    control: Option<&TmuxControl<'_>>,
) -> Result<(), SubmissionError> {
    let scope = submission_fence::idle_stash_scope();
    let request = Request {
        session,
        prompt,
        text,
        cancel,
        timing: &busy_inject::TIMING,
        warm: readiness == PromptReadinessKind::ProvenWarmFollowup,
        channel: scope.as_ref().map(|(_, context)| context.channel),
        control,
    };
    let modal = std::cell::Cell::new(false);
    let result = match scope {
        Some((_, context)) if !context.available || context.target != session => {
            InputRun::Refused(InputRefusal::IdentityMismatch)
        }
        Some((fence, context)) => {
            let stash = control.is_none()
                && (fence.stash_any_channel() || busy_inject::stash_enabled(Some(context.channel)));
            let authority = ManagedAuthority {
                fence,
                session: session.into(),
            };
            run(&authority, stash, (&request, &modal))
        }
        // No channel is known here, so a visible draft is never parked; a pane held for draft
        // recovery still takes no automatic write.
        None => {
            if composer_lock::draft_guarded(session) {
                composer_lock::with_composer_mutation_lock(session, || {
                    admit_automatic_write(session, readiness)
                })?;
            }
            run(&Unmanaged, false, (&request, &modal))
        }
    };
    guarded_outcome::finish(&result);
    SubmissionError::from_run(result)
        .map_err(|error| preparation_hold::idle_stash_stopped(session, error, modal.get()))
}

#[cfg(not(unix))]
fn submit(
    _session: &str,
    _prompt: &str,
    _text: &str,
    _readiness: PromptReadinessKind,
    _cancel: Option<&CancelToken>,
    _control: Option<&TmuxControl<'_>>,
) -> Result<(), SubmissionError> {
    Err("claude tui input needs a unix tmux pane".to_string().into())
}

#[cfg(unix)]
trait StashAuthority {
    fn admits(&self, session: &str) -> bool;
    fn claim(&self, _session: &str) -> Result<(), String> {
        submission_fence::before_first_payload()
    }
}

#[cfg(unix)]
struct Request<'a> {
    session: &'a str,
    prompt: &'a str,
    text: &'a str,
    cancel: Option<&'a CancelToken>,
    timing: &'a Timing,
    warm: bool,
    channel: Option<u64>,
    control: Option<&'a TmuxControl<'a>>,
}

#[cfg(unix)]
fn refused(reason: Refusal) -> InputRun {
    InputRun::Refused(InputRefusal::Composer(reason))
}

#[cfg(unix)]
/// `modal` records whether the one capture before any key refused the pane for a modal.
fn run(
    authority: &dyn StashAuthority,
    stash_allowed: bool,
    (request, modal): (&Request<'_>, &std::cell::Cell<bool>),
) -> InputRun {
    let session = request.session;
    composer_lock::try_with_composer_mutation_lock(session, || {
        if !authority.admits(session) || request.control.is_some_and(|control| !control.current()) {
            return InputRun::Refused(InputRefusal::IdentityMismatch);
        }
        guarded_outcome::receipt(session, request.prompt);
        if cancel_requested(request.cancel) {
            return InputRun::Cancelled { confirmed: 0 };
        }
        let Ok(pane) = busy_inject::BusyTarget::with_program(session, "tmux".into()) else {
            return InputRun::Refused(InputRefusal::IdentityMismatch);
        };
        if request.control.is_some()
            && !super::super::host_input::observe_draft(session)
                .as_deref()
                .is_none_or(|capture| {
                    !matches!(
                        super::super::busy_inject::composer_owner(capture),
                        super::super::busy_inject::ComposerOwner::Person
                            | super::super::busy_inject::ComposerOwner::AgentDesk
                    )
                })
        {
            return refused(Refusal::NotReady);
        }
        let park = match super::super::readiness::idle::before_paste(&pane, stash_allowed) {
            Ok(park) => park,
            Err(veto) => {
                super::super::readiness::watch_current(session, None);
                modal.set(veto == busy_inject::Veto::Modal);
                return refused(Refusal::NotReady);
            }
        };
        let Some(proof) = super::super::readiness::observe(session, None) else {
            super::super::readiness::watch_current(session, None);
            return refused(Refusal::NotReady);
        };
        let Some(reservation) = super::super::readiness::reserve(proof) else {
            super::super::readiness::watch_current(session, None);
            return refused(Refusal::NotReady);
        };
        if let Err(error) = reservation.reserve_thread_body(request.channel, request.warm) {
            tracing::warn!(session, %error, "Claude thread input withheld before the first key");
            reservation.not_sent();
            return refused(Refusal::NotReady);
        }
        if authority.claim(session).is_err() {
            reservation.not_sent();
            return refused(Refusal::SubmissionFence);
        }
        // A stop that took the writer token's gate first leaves the pane without a key.
        if !reservation.current() {
            super::super::readiness::watch_current(session, None);
            reservation.not_sent();
            return refused(Refusal::NotReady);
        }
        if !crate::services::claude_tui::guarded_outcome::first_key() {
            reservation.not_sent();
            return InputRun::Cancelled { confirmed: 0 };
        }
        guarded_outcome::begin();
        crate::services::tui_prompt_dedupe::record_discord_originated_prompt(
            "claude",
            session,
            request.prompt,
        );
        let nonce = busy_inject::fresh_nonce();
        let submit = match request.control {
            Some(control) => {
                stash::submit_control(&pane, &nonce, request.text, request.timing, control)
            }
            None => stash::submit(&pane, &nonce, request.text, request.timing, park),
        };
        match submit {
            Outcome::Injected => {
                reservation.sent();
                InputRun::Applied
            }
            Outcome::NotSent(_) => {
                reservation.not_sent();
                refused(Refusal::CaptureUnavailable)
            }
            Outcome::Failed(error) => InputRun::Indeterminate {
                confirmed: 0,
                cause: StopCause::Send(format!("managed idle input write failed: {error:?}")),
            },
        }
    })
    .unwrap_or_else(|| refused(Refusal::WriterContended))
}

#[cfg(unix)]
struct ManagedAuthority {
    fence: std::sync::Arc<dyn submission_fence::SubmissionFence>,
    session: String,
}
#[cfg(unix)]
impl StashAuthority for ManagedAuthority {
    fn admits(&self, session: &str) -> bool {
        self.session == session && self.fence.idle_stash_admits(session)
    }
    fn claim(&self, session: &str) -> Result<(), String> {
        self.fence
            .claim_idle_stash(session)
            .map_err(|error| error.to_string())
    }
}

#[cfg(unix)]
struct Unmanaged;
#[cfg(unix)]
impl StashAuthority for Unmanaged {
    fn admits(&self, _session: &str) -> bool {
        true
    }
}

// A watcher can suggest a wake; it neither claims an attempt nor removes draft protection.
#[cfg(unix)]
pub fn wake_hint(session: &str) -> Option<String> {
    wake_hint_observed(session).ok().flatten()
}

#[cfg(unix)]
#[derive(Debug)]
pub struct WakeHintUnavailable;

/// Failed observation cannot authorize skipping a capped head; confirmed non-targets can.
#[cfg(unix)]
pub fn wake_hint_observed(session: &str) -> Result<Option<String>, WakeHintUnavailable> {
    let Some(binding) =
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(session)
    else {
        return Ok(None);
    };
    let path = std::path::PathBuf::from(binding.output_path);
    if binding.runtime_kind != crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui {
        return Ok(None);
    }
    match observe_claude_jsonl_turn_state(&path) {
        TuiTurnState::Idle => {}
        TuiTurnState::Unknown => return Err(WakeHintUnavailable),
        _ => return Ok(None),
    }
    composer_lock::try_with_composer_permit(session, |_| {
        let pane = match SubmissionTmux.pin_guarded(session) {
            Ok(pane) => pane,
            Err(InputRefusal::Composer(Refusal::UnpredictableRender)) => return Ok(None),
            Err(_) => return Err(WakeHintUnavailable),
        };
        let capture = pane.capture_draft().ok_or(WakeHintUnavailable)?;
        if composer_lock::composer_admission(session, || Some(capture.clone()))
            != composer_lock::ComposerAdmission::StashOnly
        {
            return Ok(None);
        }
        match observe_claude_jsonl_turn_state(&path) {
            TuiTurnState::Idle => {}
            TuiTurnState::Unknown => return Err(WakeHintUnavailable),
            _ => return Ok(None),
        }
        let screen::Composer::Text(draft) = screen::input_box(&capture) else {
            return Ok(None);
        };
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::metadata(path).map_err(|_| WakeHintUnavailable)?;
        Ok(Some(format!(
            "{:?}/{draft:?}/{}/{}/{}",
            pane.identity(),
            metadata.dev(),
            metadata.ino(),
            metadata.len()
        )))
    })
    .ok_or(WakeHintUnavailable)?
}

#[cfg(all(any(test, feature = "test-support"), unix))]
#[path = "submission_tests.rs"]
pub mod tests;
