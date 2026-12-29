use super::claude_stop_delivery::ClaudeTuiInterruptPhase;
use crate::services::claude_tui::activity::{self, Foreground, Snapshot};
use crate::services::session_host::Osc7501State;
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
    matches_source: bool,
}

impl ForegroundEvidence {
    pub(super) fn observe(
        session: &str,
        path: &str,
        nonce: Option<&str>,
        reported: Option<Osc7501State>,
    ) -> Self {
        let snapshot = activity::observe_for_stop(session, reported);
        let matches_source = snapshot.foreground_matches(Path::new(path), nonce, None, None);
        Self {
            snapshot,
            matches_source,
        }
    }

    pub(super) fn phase(&self) -> ClaudeTuiInterruptPhase {
        use ClaudeTuiInterruptPhase::*;
        match self.snapshot.foreground {
            Foreground::Generating | Foreground::Tool if self.matches_source => ActiveGeneration,
            Foreground::Submitted => UserSubmitted,
            Foreground::Idle => PromptReady,
            _ => Ambiguous,
        }
    }

    pub(super) fn still_active(&self, now: &Self) -> bool {
        self.matches_source && now.matches_source && self.snapshot.same_turn(&now.snapshot)
    }
}
