//! Closed values shared by replay observation and its sealed evidence.
#[path = "replay_evidence/live.rs"]
pub(crate) mod live;
#[path = "replay_evidence/recovery.rs"]
pub mod recovery;

/// A terminal the provider itself reported, not one a wrapper synthesised.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalKind {
    Done,
    Error,
}
