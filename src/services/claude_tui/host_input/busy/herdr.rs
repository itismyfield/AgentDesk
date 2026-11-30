//! The existing bound Herdr transaction, with no fallback to another host.
use super::{BusyObservation, BusyOutcome, BusyReport, BusyState, HeldReason};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::claude_tui::busy_inject::{self, Request, Screen, Veto};
use crate::services::claude_tui::composer_lock::DraftSighting;
use crate::services::claude_tui::host_input::{InputRun, run_herdr};
use crate::services::claude_tui::input::TuiInputAction;
use crate::services::claude_tui::owner_input;
use crate::services::claude_tui::source_verify::{
    self, Observation as SourceObservation, PinJudgment,
};
use crate::services::session_host::{
    AuthorizedHostTarget, HerdrMutation, HerdrTarget, HostKey, HostKind, HostMutation,
    SubmitPayload, host_for,
};
use crate::services::tui_input::human_frame::history;
use crate::services::tui_prompt_dedupe::binding_events::SourceId;
use crate::services::tui_prompt_dedupe::{self, binding_events};
use std::sync::Arc;

pub(super) struct Adapter {
    pub(super) target: HerdrTarget,
    pub(super) writer: Option<String>,
    pub(super) observation: Option<BusyObservation>,
}

impl Adapter {
    pub(super) fn submit(&self, request: &Request<'_>) -> BusyReport {
        let Some(writer) = self.writer.as_deref() else {
            return BusyReport::refused("owner Herdr input without a writer".into());
        };
        if let Err(reason) = owner_input::bind_writer(writer) {
            return BusyReport::refused(reason);
        }
        let Some(capture) = self.target.capture_ansi(-80) else {
            return BusyReport::not_sent(
                Veto::PaneUnavailable,
                self.observation.as_ref().map(BusyObservation::probe),
            );
        };
        if busy_inject::modal(&capture) {
            if let Some(observation) = self.observation.as_ref() {
                return BusyReport::not_sent(Veto::Modal, Some(observation.probe()));
            }
            let target = self.target.clone();
            let probe = move || match target.capture_ansi(-80) {
                Some(capture) if !busy_inject::modal(&capture) => Screen::Ready,
                Some(_) => Screen::Blocked,
                None => Screen::Unknown,
            };
            return BusyReport::not_sent(Veto::Modal, Some(Box::new(probe)));
        }
        let Ok(offset) = std::fs::metadata(request.transcript).map(|meta| meta.len()) else {
            return BusyReport::not_sent(
                Veto::TranscriptUnavailable,
                self.observation.as_ref().map(BusyObservation::probe),
            );
        };
        let frame = busy_inject::frame(
            request.source,
            request.author,
            request.name,
            request.nonce,
            request.text,
        );
        let who = ("claude", request.session, request.nonce, request.author);
        if history::register(who, request.transcript, offset, &frame).is_err() {
            return BusyReport::not_sent(Veto::LoadFailed, None);
        }
        let withdrawn = || {
            history::withdraw(request.nonce, request.transcript);
            BusyReport::refused("owner_refused".into())
        };
        if owner_input::ready_payload().is_err() {
            return withdrawn();
        }
        let park = busy_inject::draft_sighting(&capture) == DraftSighting::PersonDraft;
        if let Some(observation) = self.observation.as_ref()
            && !observation.admits(request)
        {
            history::withdraw(request.nonce, request.transcript);
            owner_input::first_key_held("busy_source_unavailable");
            return observation.held();
        }
        if park {
            owner_input::keyed();
            let parked = (self.target.pin(HerdrMutation::Input).ok()).and_then(|()| {
                host_for(HostKind::Herdr)
                    .submit(
                        AuthorizedHostTarget::herdr(&self.target),
                        SubmitPayload::Keys(&[HostKey::CtrlS]),
                    )
                    .into_herdr()
                    .ok()
            });
            if parked != Some(HostMutation::Confirmed) {
                return BusyReport::outcome(BusyOutcome::Failed("stash_failed"));
            }
        }
        if owner_input::start_payload().is_err() {
            return match park {
                true => BusyReport::outcome(BusyOutcome::Failed("stash_failed")),
                false => withdrawn(),
            };
        }
        if let Some(observation) = self.observation.as_ref()
            && !observation.admits(request)
        {
            if park {
                return BusyReport::outcome(BusyOutcome::Uncertain("source_changed"));
            }
            history::withdraw(request.nonce, request.transcript);
            owner_input::first_key_held("busy_source_unavailable");
            return observation.held();
        }
        owner_input::keyed();
        let plan = [
            TuiInputAction::PasteBuffer(frame.clone()),
            TuiInputAction::Enter,
        ];
        BusyReport::outcome(match run_herdr(&self.target, &plan, None) {
            InputRun::Applied => {
                receipt(request, frame, offset, self.target.clone());
                BusyOutcome::Submitted
            }
            InputRun::Refused(_) if !park => {
                history::withdraw(request.nonce, request.transcript);
                owner_input::first_key_held("PaneUnavailable");
                return BusyReport::not_sent(
                    Veto::PaneUnavailable,
                    self.observation.as_ref().map(BusyObservation::probe),
                );
            }
            InputRun::Refused(_) => BusyOutcome::Failed("stash_failed"),
            InputRun::Indeterminate { confirmed: 0, .. } | InputRun::Cancelled { confirmed: 0 } => {
                BusyOutcome::Uncertain("paste_failed")
            }
            _ => BusyOutcome::Uncertain("enter_failed"),
        })
    }
}

/// Waits for the frame's transcript record, then judges an earlier input hold of the session once.
fn receipt(request: &Request<'_>, text: String, offset: u64, target: HerdrTarget) {
    let (path, nonce) = (request.transcript.to_path_buf(), request.nonce.to_string());
    let session = request.session.to_owned();
    let scope = history::ReceiptScope::capture();
    let timing = &busy_inject::TIMING;
    let _ = std::thread::Builder::new()
        .name("claude-receipt".into())
        .spawn(move || {
            let deadline = std::time::Instant::now() + timing.confirm_window;
            let receipt = (path.as_path(), offset, nonce.as_str(), text.as_str());
            let wait = || busy_inject::await_receipt(receipt, deadline, timing.confirm_poll);
            let result = scope.enter(wait);
            tracing::debug!(%nonce, ?result, "Claude Herdr injection receipt diagnostic");
            use crate::services::claude::herdr_turn::hold_resolve::{LivePorts, after_busy};
            let target = &target;
            after_busy(
                &session,
                target.execution_nonce(),
                &LivePorts {
                    target,
                    notice: None,
                },
            );
        });
}

mod context {
    use super::{HerdrTarget, SourceId};

    #[derive(Clone)]
    pub struct Source {
        pub(in crate::services::claude_tui::host_input::busy) id: SourceId,
        pub(in crate::services::claude_tui::host_input::busy) offset: u64,
    }

    pub struct Context {
        pub(super) channel: u64,
        pub(in crate::services::claude_tui::host_input::busy) logical: String,
        pub(super) nonce: String,
        pub(super) output_ready: fn(u64) -> bool,
        pub(in crate::services::claude_tui::host_input::busy) target: HerdrTarget,
        pub(in crate::services::claude_tui::host_input::busy) writer: String,
        pub(in crate::services::claude_tui::host_input::busy) attempt_target: serde_json::Value,
    }
}

#[cfg(not(any(test, feature = "test-support")))]
pub(crate) use context::{Context, Source};
#[cfg(any(test, feature = "test-support"))]
pub use context::{Context, Source};

mod reading {
    use super::{BusyState, HeldReason, Source};

    pub struct Reading {
        pub(in super::super) state: BusyState,
        pub(in super::super) held_reason: Option<HeldReason>,
        pub(in super::super) source: Option<Source>,
        pub(in super::super) idle_verified: bool,
    }
}

#[cfg(not(any(test, feature = "test-support")))]
pub(crate) use reading::Reading;
#[cfg(any(test, feature = "test-support"))]
pub use reading::Reading;

#[cfg(any(test, feature = "test-support"))]
impl Source {
    /// The bound transcript source, for tests outside this module.
    pub fn id_for_test(&self) -> SourceId {
        self.id.clone()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Context {
    /// A read context built field by field, for tests outside this module.
    pub fn for_test(
        channel: u64,
        logical: String,
        nonce: String,
        output_ready: fn(u64) -> bool,
        target: HerdrTarget,
        writer: String,
        attempt_target: serde_json::Value,
    ) -> Self {
        Self {
            channel,
            logical,
            nonce,
            output_ready,
            target,
            writer,
            attempt_target,
        }
    }

    pub fn output_ready_for_test(&self) -> fn(u64) -> bool {
        self.output_ready
    }

    pub fn target_for_test(&self) -> &HerdrTarget {
        &self.target
    }

    pub fn writer_for_test(&self) -> &str {
        &self.writer
    }

    pub fn attempt_target_for_test(&self) -> &serde_json::Value {
        &self.attempt_target
    }

    pub fn read_for_test(&self) -> Reading {
        self.read()
    }

    pub fn current_source_for_test(
        &self,
        authority: &crate::services::tmux_common::TmuxSourceAuthority<'_>,
    ) -> Option<Source> {
        self.current_source(authority)
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Reading {
    pub fn state_for_test(&self) -> BusyState {
        self.state
    }

    pub fn idle_verified_for_test(&self) -> bool {
        self.idle_verified
    }
}

impl Reading {
    fn idle() -> Self {
        Self {
            state: BusyState::Idle,
            held_reason: None,
            source: None,
            idle_verified: true,
        }
    }

    fn held(reason: HeldReason) -> Self {
        Self {
            state: BusyState::Held,
            held_reason: Some(reason),
            source: None,
            idle_verified: false,
        }
    }
}

pub fn observe(
    (channel, logical, nonce): (u64, &str, &str),
    (target, writer, attempt_target): (HerdrTarget, String, serde_json::Value),
    output_ready: fn(u64) -> bool,
) -> BusyObservation {
    let context = Arc::new(Context {
        channel,
        logical: logical.into(),
        nonce: nonce.into(),
        output_ready,
        target,
        writer,
        attempt_target,
    });
    let read = context.read();
    BusyObservation {
        context: Some(context),
        state: read.state,
        held_reason: read.held_reason,
        source: read.source,
    }
}

impl Context {
    pub(super) fn read(&self) -> Reading {
        if !self.target.execution_alive() {
            return Reading::held(HeldReason::ExecutionDead);
        }
        if self.cleared() || self.idle_ready() {
            return Reading::idle();
        }
        if !(self.output_ready)(self.channel) {
            return Reading::held(HeldReason::OutputNotReady);
        }
        match self.target.capture_ansi(-80) {
            None => return Reading::held(HeldReason::CaptureUnreadable),
            Some(capture) if busy_inject::modal(&capture) => {
                return Reading::held(HeldReason::Modal);
            }
            Some(_) => {}
        }
        crate::services::tmux_common::try_with_tmux_source_authority(&self.logical, |authority| {
            // A clear delegates before a new file exists; no pane socket is read under this lock.
            if self.cleared() {
                return Reading::idle();
            }
            let Some(source) = self.current_source(authority) else {
                return Reading::held(HeldReason::SourceMissing);
            };
            let state = crate::services::tui_turn_state::observe_claude_jsonl_running_turn_state(
                &source.id.path,
            );
            if self
                .current_source(authority)
                .is_none_or(|again| again.id != source.id)
            {
                return Reading::held(HeldReason::SourceChanged);
            }
            let (state, held_reason) = match state {
                crate::services::tui_turn_state::TuiTurnState::Idle => (BusyState::Idle, None),
                state if state.is_busy() => (BusyState::Busy, None),
                _ => (BusyState::Held, Some(HeldReason::JsonlUnknown)),
            };
            Reading {
                state,
                held_reason,
                source: Some(source),
                idle_verified: false,
            }
        })
        .unwrap_or_else(|| Reading::held(HeldReason::SourceAuthorityBusy))
    }

    // This only delegates; the Idle driver reserves and checks again before its first key.
    fn idle_ready(&self) -> bool {
        use crate::services::claude_tui::readiness;
        use crate::services::tui_prompt_dedupe::binding_context::{
            SpawnNonceMarker, observe_spawn_nonce_marker,
        };
        let current = || {
            self.target.execution_alive()
                && matches!(observe_spawn_nonce_marker(&self.logical),
                    SpawnNonceMarker::Known(nonce) if nonce == self.nonce)
        };
        if !current() {
            return false;
        }
        let Some(binding) = tui_prompt_dedupe::runtime_binding_for_tmux_session(&self.logical)
            .filter(|binding| binding.runtime_kind == RuntimeHandoffKind::ClaudeTui)
        else {
            return false;
        };
        let path = Some(std::path::Path::new(&binding.output_path));
        let Some(proof) = readiness::observe(&self.logical, path)
            .or_else(|| readiness::observe_restored_reply(&self.logical, path))
        else {
            return false;
        };
        if proof.restart()
            && !self
                .target
                .capture_ansi(-80)
                .as_deref()
                .is_some_and(crate::services::claude::herdr_turn::composer::restored_screen_idle)
        {
            return false;
        }
        let Some(reservation) = readiness::reserve(proof) else {
            return false;
        };
        let valid = reservation.current()
            && current()
            && tui_prompt_dedupe::runtime_binding_for_tmux_session(&self.logical).is_some_and(
                |present| {
                    present.runtime_kind == binding.runtime_kind
                        && present.output_path == binding.output_path
                },
            );
        reservation.not_sent();
        valid
    }

    fn cleared(&self) -> bool {
        crate::services::claude::herdr_turn::awaited_clear(self.channel, &self.logical, &self.nonce)
            .is_some()
    }

    fn current_source(
        &self,
        authority: &crate::services::tmux_common::TmuxSourceAuthority<'_>,
    ) -> Option<Source> {
        let (pin, history) =
            binding_events::claude_history_at(self.channel, &self.logical, Some(&self.nonce))
                .ok()?;
        let (pin, pinned_at) = pin?;
        let current = history
            .current
            .as_ref()
            .filter(|_| history.complete && history.awaiting.is_none())?;
        if current.pin.as_ref() != Some(&pin) || current.session != pin.session_id {
            return None;
        }
        let tui_prompt_dedupe::RuntimeObservation::Present(binding) =
            tui_prompt_dedupe::runtime_observation_under_source_authority(authority)
        else {
            return None;
        };
        if binding.runtime_kind != RuntimeHandoffKind::ClaudeTui
            || binding.session_id.as_deref() != Some(pin.session_id.as_str())
            || std::path::Path::new(&binding.output_path) != pin.path.as_path()
        {
            return None;
        }
        let opened = source_verify::observe_transcript(&pin.path);
        let checked = source_verify::judge_pin(
            Some(&pin),
            pinned_at,
            &pin.session_id,
            &pin.path,
            SourceObservation::Opened(opened.as_ref()),
        );
        if checked != PinJudgment::Verified(pin.clone()) {
            return None;
        }
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(&pin.path).ok()?;
        (meta.dev() == pin.dev && meta.ino() == pin.ino).then_some(Source {
            id: pin,
            offset: meta.len(),
        })
    }
}
