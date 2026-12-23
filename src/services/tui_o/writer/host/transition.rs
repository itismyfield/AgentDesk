use super::*;
use crate::services::tui_o::writer::actor::codex_submission;

impl<I: HostIo> Hosted<'_, I> {
    pub(super) fn spawn_submission<T>(
        &self,
        suspension: super::super::suspension::Suspension,
        spawn: impl FnOnce() -> T,
    ) -> (Option<codex_submission::Port>, T) {
        if self.provider == ShadowProvider::Codex {
            let (submission, commands) = codex_submission::Port::new(self.claim.generation);
            let submission = submission.with_suspension(suspension);
            (
                Some(submission),
                codex_submission::spawning(commands, spawn),
            )
        } else {
            (None, spawn())
        }
    }
}

impl Readiness {
    pub(super) fn register_submission(
        &self,
        channel: u64,
        submission: Option<codex_submission::Port>,
    ) {
        if let Some(live) = locked(&self.live).get_mut(&channel) {
            live.submission = submission;
        }
    }
}
