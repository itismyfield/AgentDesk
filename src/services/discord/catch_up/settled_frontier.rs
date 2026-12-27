#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct SettledFrontier {
    newest_settled: Option<u64>,
    first_blocked_id: Option<u64>,
}

impl SettledFrontier {
    pub(super) fn behind(barrier: Option<u64>) -> Self {
        Self {
            newest_settled: None,
            first_blocked_id: barrier,
        }
    }

    pub(super) fn can_settle(&self, message_id: u64) -> bool {
        self.first_blocked_id
            .is_none_or(|barrier| message_id < barrier)
    }

    pub(super) fn settle(&mut self, message_id: u64) {
        if self.can_settle(message_id) {
            self.newest_settled = Some(
                self.newest_settled
                    .map_or(message_id, |n| n.max(message_id)),
            );
        }
    }

    pub(super) fn seal(&mut self, message_id: u64) {
        self.first_blocked_id = Some(
            self.first_blocked_id
                .map_or(message_id, |b| b.min(message_id)),
        );
    }

    pub(super) fn newest(&self) -> Option<u64> {
        self.newest_settled.filter(|&id| self.can_settle(id))
    }

    pub(super) fn retained_barrier(
        &self,
        scan_checkpoint: Option<u64>,
        exhausted: bool,
    ) -> Option<RetainedBarrier> {
        let barrier = self.first_blocked_id?;
        Some(RetainedBarrier {
            barrier,
            retry_after: self.retry_after(scan_checkpoint, barrier),
            exhausted,
        })
    }

    pub(super) fn retry_after(&self, scan_checkpoint: Option<u64>, current_mid: u64) -> u64 {
        let candidate = self
            .newest_settled
            .max(scan_checkpoint)
            .unwrap_or_else(|| current_mid.saturating_sub(1));
        clamp_retry_cursor(candidate, self.first_blocked_id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RetainedBarrier {
    pub(super) barrier: u64,
    pub(super) retry_after: u64,
    pub(super) exhausted: bool,
}

pub(super) fn clamp_retry_cursor(candidate: u64, barrier: Option<u64>) -> u64 {
    barrier.map_or(candidate, |b| candidate.min(b.saturating_sub(1)))
}
