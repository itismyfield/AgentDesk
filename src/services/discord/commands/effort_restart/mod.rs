//! `/effort` on a local tmux TUI or a Herdr Codex pane: the TUI ends at once, cutting only the
//! turn it captured, and that turn is owed one continuation on the same native session.
mod herdr;
pub(in crate::services::discord) mod intent;
mod notice;
mod recovery;
mod tmux;
mod witness;

pub(in crate::services::discord::commands) use herdr::live as live_execution;
pub(in crate::services::discord) use herdr::notice as herdr_notice;
pub(in crate::services::discord) use recovery::{kick, resume_owed};
pub(in crate::services::discord) use tmux::{Restart, restart};
