//! `/effort` on a local tmux TUI or a Herdr Codex pane: the TUI ends at once, cutting only the
//! turn it captured, and that turn is owed one continuation on the same native session.
mod herdr;
mod notice;
mod recovery;
mod tmux;
mod witness;

pub(in crate::services::discord) use herdr::{herdr_resume, notice as herdr_notice};
pub(in crate::services::discord) use recovery::{kick, resume_owed};
pub(in crate::services::discord) use tmux::{Restart, restart};

#[cfg(test)]
pub(in crate::services::discord) fn record_for_test(
    root: &std::path::Path,
    channel: u64,
    session: &str,
    operation: &str,
) -> Result<bool, String> {
    let bound = witness::bound(
        &crate::services::provider::ProviderKind::Claude,
        channel,
        session,
    )?
    .ok_or("missing fixture binding")?;
    witness::record(root, bound, operation)
}
