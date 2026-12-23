const DEAD_PANE_CONFIRMATIONS: usize = 3;

#[derive(Default)]
pub(crate) struct ConfirmedDeadPane(usize);

impl ConfirmedDeadPane {
    pub(crate) fn reset(&mut self) {
        self.0 = 0;
    }

    pub(crate) fn is_confirming_death(&self) -> bool {
        self.0 > 0 && self.0 < DEAD_PANE_CONFIRMATIONS
    }

    pub(crate) fn observe(
        &mut self,
        liveness: crate::services::session_host::HostLiveness,
        rollout: Option<(&std::fs::File, u64)>,
    ) -> bool {
        let quiet = rollout.is_none_or(|(file, offset)| {
            file.metadata()
                .is_ok_and(|metadata| metadata.len() <= offset)
        });
        if liveness == crate::services::session_host::HostLiveness::DeadOrAbsent && quiet {
            self.0 = self.0.saturating_add(1);
        } else {
            self.reset();
        }
        self.0 >= DEAD_PANE_CONFIRMATIONS
    }
}
