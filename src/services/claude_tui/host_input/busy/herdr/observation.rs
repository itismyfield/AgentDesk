//! Classifies a single Herdr Busy observation for routing and diagnostics.
use super::{BusyState, Context, HeldReason, Reading, Source, busy_inject};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::claude_tui::source_verify::{
    self, Observation as SourceObservation, PinJudgment,
};
use crate::services::tui_prompt_dedupe::{self, binding_events};
use crate::services::tui_turn_state::{TuiTurnState, observe_claude_jsonl_running_turn_state};

impl Context {
    pub(in super::super) fn read(&self) -> Reading {
        observe(
            || self.target.execution_alive(),
            || self.cleared() || self.idle_ready(),
            || (self.output_ready)(self.channel),
            || self.target.capture_ansi(-80),
            || {
                crate::services::tmux_common::try_with_tmux_source_authority(
                    &self.logical,
                    |authority| {
                        // A clear delegates before a new file exists.
                        if self.cleared() {
                            return Reading::idle();
                        }
                        observe_source(|| self.current_source(authority))
                    },
                )
                .unwrap_or_else(|| Reading::held(HeldReason::SourceAuthorityBusy))
            },
        )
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

    pub(super) fn current_source(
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

fn observe(
    execution_alive: impl FnOnce() -> bool,
    idle: impl FnOnce() -> bool,
    output_ready: impl FnOnce() -> bool,
    capture: impl FnOnce() -> Option<String>,
    source: impl FnOnce() -> Reading,
) -> Reading {
    if !execution_alive() {
        return Reading::held(HeldReason::ExecutionDead);
    }
    if idle() {
        return Reading::idle();
    }
    if !output_ready() {
        return Reading::held(HeldReason::OutputNotReady);
    }
    let Some(capture) = capture() else {
        return Reading::held(HeldReason::CaptureUnreadable);
    };
    if busy_inject::modal(&capture) {
        return Reading::held(HeldReason::Modal);
    }
    source()
}

fn observe_source(mut read_source: impl FnMut() -> Option<Source>) -> Reading {
    let Some(source) = read_source() else {
        return Reading::held(HeldReason::SourceMissing);
    };
    let state = observe_claude_jsonl_running_turn_state(&source.id.path);
    if read_source().is_none_or(|again| again.id != source.id) {
        return Reading::held(HeldReason::SourceChanged);
    }
    let (state, held_reason) = match state {
        TuiTurnState::Idle => (BusyState::Idle, None),
        TuiTurnState::Streaming | TuiTurnState::UserSubmitted => (BusyState::Busy, None),
        TuiTurnState::Unknown => (BusyState::Held, Some(HeldReason::JsonlUnknown)),
    };
    Reading {
        state,
        held_reason,
        source: Some(source),
        idle_verified: false,
    }
}

#[cfg(test)]
mod tests;
