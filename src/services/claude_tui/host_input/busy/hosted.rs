mod observation;

use super::{BusyObservation, BusyOutcome, BusyRefusal, BusyReport, BusyState, HeldReason};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::claude_tui::busy_inject::{self, Request, Veto};
use crate::services::claude_tui::host_input::{HostedPane, InputRun};
use crate::services::claude_tui::owner_input;
use crate::services::claude_tui::source_verify::{
    self, Observation as SourceObservation, PinJudgment,
};
use crate::services::provider::ProviderKind;
use crate::services::session_host;
use crate::services::tui_input::human_frame::history;
use crate::services::tui_prompt_dedupe::binding_events::SourceId;
use crate::services::tui_prompt_dedupe::{self, binding_events};
use std::sync::Arc;

pub(super) struct Adapter {
    pub(super) target: Arc<dyn HostedPane>,
    pub(super) writer: String,
    pub(super) observation: Option<BusyObservation>,
}

impl Adapter {
    pub(super) fn submit(&self, request: &Request<'_>) -> BusyReport {
        if let Err(reason) = owner_input::bind_writer(&self.writer) {
            return BusyReport::refused(BusyRefusal::Other(reason));
        }
        let probe = || self.observation.as_ref().map(BusyObservation::probe);
        if !self.target.present() || !self.target.alive() {
            return BusyReport::not_sent(Veto::PaneUnavailable, probe());
        }
        let Ok(offset) = std::fs::metadata(request.transcript).map(|meta| meta.len()) else {
            return BusyReport::not_sent(Veto::TranscriptUnavailable, probe());
        };
        let frame = busy_inject::frame(
            request.source,
            request.author,
            request.name,
            request.nonce,
            request.text,
        );
        let who = ("claude", request.session, request.nonce);
        if history::validate_prepared_frame(who, request.transcript, offset, &frame).is_err() {
            return BusyReport::not_sent(Veto::LoadFailed, None);
        }
        let target_refusal = || {
            let observation = self.observation.as_ref()?;
            if observation.admits(request) {
                return None;
            }
            owner_input::first_key_held(&BusyRefusal::TargetChanged.detail());
            Some(observation.target_changed())
        };
        if owner_input::ready_payload().is_err() {
            return BusyReport::refused(BusyRefusal::Owner);
        }
        if let Some(refusal) = target_refusal() {
            return refusal;
        }
        if owner_input::start_payload().is_err() {
            return BusyReport::refused(BusyRefusal::Owner);
        }
        if let Some(refusal) = target_refusal() {
            return refusal;
        }
        owner_input::keyed();
        BusyReport::outcome(match self.target.paste(&ProviderKind::Claude, &frame) {
            InputRun::Applied => {
                let receipt =
                    busy_inject::confirm_sent(request, offset, &frame, &busy_inject::TIMING);
                match receipt {
                    Ok(()) => BusyOutcome::Submitted,
                    Err(error) => BusyOutcome::Uncertain(error.reason()),
                }
            }
            InputRun::Refused(_) => {
                owner_input::first_key_held("PaneUnavailable");
                return BusyReport::not_sent(Veto::PaneUnavailable, probe());
            }
            InputRun::Indeterminate { confirmed: 0, .. } | InputRun::Cancelled { confirmed: 0 } => {
                BusyOutcome::Uncertain("paste_failed")
            }
            _ => BusyOutcome::Uncertain("enter_failed"),
        })
    }
}

#[derive(Clone)]
pub struct Source {
    pub(super) id: SourceId,
    pub(super) offset: u64,
}

pub struct Context {
    channel: u64,
    pub(super) logical: String,
    nonce: String,
    output_ready: fn(u64) -> bool,
    pub(super) target: Arc<dyn HostedPane>,
    pub(super) writer: String,
    pub(super) attempt_target: serde_json::Value,
}

pub struct Reading {
    pub(super) state: BusyState,
    pub(super) held_reason: Option<HeldReason>,
    pub(super) source: Option<Source>,
    pub(super) idle_verified: bool,
}

#[cfg(any(test, feature = "test-support"))]
impl Source {
    pub fn id_for_test(&self) -> SourceId {
        self.id.clone()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Context {
    pub fn for_test(
        channel: u64,
        logical: String,
        nonce: String,
        output_ready: fn(u64) -> bool,
        target: Arc<dyn HostedPane>,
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

    pub fn target_for_test(&self) -> &Arc<dyn HostedPane> {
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
        authority: &session_host::TmuxSourceAuthority<'_>,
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
    (target, writer, attempt_target): (Arc<dyn HostedPane>, String, serde_json::Value),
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
    let source = read.source.filter(|_| context.accepts_output());
    BusyObservation {
        context: Some(context),
        state: read.state,
        held_reason: read.held_reason,
        source,
    }
}

impl Context {
    pub(super) fn accepts_output(&self) -> bool {
        (self.output_ready)(self.channel)
    }

    pub(super) fn bound_source(&self) -> Option<Source> {
        if !self.target.alive() {
            return None;
        }
        session_host::try_with_tmux_source_authority(&self.logical, |authority| {
            self.current_source(authority)
        })
        .flatten()
    }

    pub(super) fn source_matches_before_key(&self, expected: &Source) -> bool {
        self.target.alive()
            && session_host::with_tmux_source_authority(&self.logical, |authority| {
                self.current_source(authority)
                    .is_some_and(|source| source.id == expected.id)
            })
            && self.accepts_output()
    }

    fn current_source(&self, authority: &session_host::TmuxSourceAuthority<'_>) -> Option<Source> {
        let (pin, history) =
            binding_events::claude_history_at(self.channel, &self.logical, Some(&self.nonce))
                .ok()?;
        self.resolve_source(authority, pin, history)
    }

    fn resolve_source(
        &self,
        authority: &session_host::TmuxSourceAuthority<'_>,
        pin: Option<binding_events::PinnedAt>,
        history: source_verify::SourceHistory,
    ) -> Option<Source> {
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
