//! Historical terminal sequences close observations without granting source ownership.

use super::*;

pub(crate) fn terminal_pending_at_seq(channel: u64, seq: u64) -> io::Result<Option<u64>> {
    let _logs = lock_logs();
    ownership_record(channel, seq, |logged| {
        if logged.event.provider != "codex"
            || !matches!(logged.event.new, BindingTarget::Rejected { .. })
        {
            return None;
        }
        logged.codex_ownership.as_ref()?.pending_seq
    })
}
