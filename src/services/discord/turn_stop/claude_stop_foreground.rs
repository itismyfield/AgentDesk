use super::claude_stop_delivery::ClaudeTuiInterruptPhase;
use crate::services::claude_tui::activity::{self, Foreground, Snapshot};
use crate::services::session_host::{
    HostError, HostMutation, HostSessionRef, InteractiveSessionHost, TmuxHost,
};
use crate::services::tui_o::shadow::{ShadowProvider, SourceBinding};
use std::path::Path;

pub(super) fn spawn_blocking<R: Send + 'static>(
    task: impl FnOnce() -> R + Send + 'static,
) -> tokio::task::JoinHandle<R> {
    #[cfg(all(any(test, feature = "test-support"), unix))]
    let root = crate::services::tui_prompt_dedupe::binding_events::test_root();
    tokio::task::spawn_blocking(move || {
        #[cfg(all(any(test, feature = "test-support"), unix))]
        let _root =
            super::codex_stop_delivery_hook_test_support::TestBindingRoot::enter(root.as_deref());
        task()
    })
}

pub(super) struct ForegroundEvidence {
    snapshot: Snapshot,
    active: bool,
}

impl ForegroundEvidence {
    pub(super) fn observe(
        session: &str,
        path: &str,
        nonce: Option<&str>,
        owned: Option<&SourceBinding>,
    ) -> Self {
        let path = Path::new(path);
        let snapshot = activity::observe_for_stop(session);
        let file = owned.map(|owned| (owned.source.dev, owned.source.ino));
        let channel = owned.map(|owned| owned.channel_id);
        let active = owned.is_none_or(|owned| {
            owned.provider == ShadowProvider::Claude && owned.source.path == path
        }) && snapshot.foreground_matches(path, nonce, file, channel);
        Self { snapshot, active }
    }

    #[cfg(unix)]
    pub(super) fn for_herdr(
        mut self,
        binding: &crate::services::tui_prompt_dedupe::TuiRuntimeBinding,
        nonce: &str,
        start: Option<&crate::services::provider::cancel_token_claude_interrupt::HerdrTurnStart>,
        screen: &str,
    ) -> (Self, Option<crate::services::tui_turn_state::TuiTurnState>) {
        use crate::services::provider::ProviderKind;
        use crate::services::tui_turn_state::{TuiTurnState, runtime_binding_turn_state};

        let structured = runtime_binding_turn_state(&ProviderKind::Claude, binding);
        match structured {
            Some(TuiTurnState::Idle) => self.active = false,
            Some(TuiTurnState::Streaming | TuiTurnState::Unknown) if !self.active => {
                self.active = start.is_some_and(|start| {
                    start.execution_nonce == nonce
                        && start.source == Path::new(&binding.output_path)
                        && binding.relay_output_path() == binding.output_path
                        && self.snapshot.herdr_stream_matches(start)
                }) && (structured == Some(TuiTurnState::Streaming)
                    || super::claude_stop_delivery::claude_tui_stop_pane_evidence(screen)
                        == (false, true, false));
            }
            _ => {}
        }
        (self, structured)
    }

    pub(super) fn phase(&self, screen: Option<&str>) -> ClaudeTuiInterruptPhase {
        use ClaudeTuiInterruptPhase::*;
        match self.snapshot.foreground {
            _ if self.active
                && screen.is_some_and(|screen| !super::claude_stop_pane::veto(screen)) =>
            {
                ActiveGeneration
            }
            Foreground::Submitted => UserSubmitted,
            Foreground::Idle => PromptReady,
            _ => Ambiguous,
        }
    }

    pub(super) fn still_active(&self, now: &Self) -> bool {
        self.active && now.active && self.snapshot.same_turn(&now.snapshot)
    }

    pub(super) fn current(&self) -> bool {
        self.active && self.snapshot.try_current()
    }
}

pub(super) fn send_escape(
    host: &dyn InteractiveSessionHost,
    session: HostSessionRef<'_>,
) -> Result<HostMutation, HostError> {
    host.send_keys(session, &["Escape"])
}

pub(super) struct TmuxForegroundProbe {
    pub(super) path: String,
    pub(super) phase: ClaudeTuiInterruptPhase,
    initial: ForegroundEvidence,
    rechecked: std::cell::Cell<Option<ForegroundEvidence>>,
}

impl TmuxForegroundProbe {
    pub(super) fn observe(session: &str, path: String, owned: Option<&SourceBinding>) -> Self {
        let screen = TmuxHost
            .capture_screen(HostSessionRef::tmux(session), -160)
            .ok();
        let initial = ForegroundEvidence::observe(session, &path, None, owned);
        Self {
            phase: initial.phase(screen.as_deref()),
            path,
            initial,
            rechecked: Default::default(),
        }
    }

    pub(super) fn recheck(
        &self,
        session: &str,
        owned: Option<&SourceBinding>,
    ) -> Result<(), String> {
        let screen = TmuxHost
            .capture_screen(HostSessionRef::tmux(session), -160)
            .ok();
        let now = ForegroundEvidence::observe(session, &self.path, None, owned);
        if !self.initial.still_active(&now)
            || now.phase(screen.as_deref()) != ClaudeTuiInterruptPhase::ActiveGeneration
        {
            return Err("Claude stop no longer has foreground permission".into());
        }
        self.rechecked.set(Some(now));
        Ok(())
    }

    fn send(&self, session: &str) -> Result<(), String> {
        if !self
            .rechecked
            .take()
            .is_some_and(|evidence| evidence.current())
        {
            return Err("Claude foreground evidence changed before Escape".into());
        }
        match send_escape(&TmuxHost, HostSessionRef::tmux(session)) {
            Ok(HostMutation::Confirmed) => Ok(()),
            result => Err(format!("Claude Escape delivery failed: {result:?}")),
        }
    }
}

pub(super) fn send_tmux_escape(
    session: &str,
    probe: Option<&TmuxForegroundProbe>,
) -> Result<(), String> {
    probe
        .ok_or("Claude stop has no foreground probe")?
        .send(session)
}
