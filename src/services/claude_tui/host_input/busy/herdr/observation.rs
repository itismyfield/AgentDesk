use super::*;
use crate::services::session_host::try_with_tmux_source_authority;

impl Context {
    pub(in crate::services::claude_tui::host_input::busy) fn read(&self) -> Reading {
        if !self.target.execution_alive() {
            return Reading::held(HeldReason::ExecutionDead);
        }
        // The recorded process can still be alive after Herdr drops its pane.
        if !self.target.present() {
            return Reading::held(HeldReason::PaneUnproven);
        }
        if self.cleared() || self.idle_ready() {
            return Reading::idle();
        }
        if !self.accepts_output() {
            return Reading::held(HeldReason::OutputNotReady);
        }
        try_with_tmux_source_authority(&self.logical, |authority| {
            // A clear delegates before a new file exists; no pane socket is read under this lock.
            if self.cleared() {
                return Reading::idle();
            }
            self.transcript(|| self.current_source(authority))
        })
        .unwrap_or_else(|| Reading::held(HeldReason::SourceAuthorityBusy))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn read_host(&self, output_ready: bool) -> Reading {
        if !output_ready {
            return Reading::held(HeldReason::OutputNotReady);
        }
        if !self.target.execution_alive() {
            return Reading::held(HeldReason::ExecutionDead);
        }
        try_with_tmux_source_authority(&self.logical, |authority| {
            self.transcript(|| {
                let (_, history) = binding_events::published_claude_history(
                    self.channel,
                    &self.logical,
                    &self.nonce,
                )?;
                let current = history.current.as_ref()?;
                let pin = current.pin.clone()?;
                self.resolve_source(authority, Some((pin, current.pinned_at)), history)
            })
        })
        .unwrap_or_else(|| Reading::held(HeldReason::SourceAuthorityBusy))
    }

    fn transcript(&self, current: impl Fn() -> Option<Source>) -> Reading {
        use crate::services::tui_turn_state::claude_idle_without_marker;

        let Some(source) = current() else {
            return Reading::held(HeldReason::SourceMissing);
        };
        let idle = claude_idle_without_marker(&source.id.path);
        if current().is_none_or(|again| again.id != source.id) {
            return Reading::held(HeldReason::SourceChanged);
        }
        // Route an undecided turn through the same receipt-tracked write as an active turn.
        let state = if idle {
            BusyState::Idle
        } else {
            BusyState::Busy
        };
        Reading {
            state,
            held_reason: None,
            source: Some(source),
            idle_verified: false,
        }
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
        let path = std::path::Path::new(&binding.output_path);
        let Some(proof) = readiness::observe_herdr_admission(&self.logical, path, || {
            self.restored_composer_ready(path)
        }) else {
            return false;
        };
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

    fn restored_composer_ready(&self, path: &std::path::Path) -> bool {
        let Some(source) = self.bound_source().filter(|source| source.id.path == path) else {
            return false;
        };
        self.target
            .capture_ansi(0)
            .as_deref()
            .is_some_and(crate::services::claude_tui::readiness::idle::verified_composer)
            && self
                .bound_source()
                .is_some_and(|current| current.id == source.id && current.offset == source.offset)
    }

    pub(in crate::services::claude_tui::host_input::busy) fn cleared(&self) -> bool {
        crate::services::claude::herdr_turn::awaited_clear(self.channel, &self.logical, &self.nonce)
            .is_some()
    }
}
