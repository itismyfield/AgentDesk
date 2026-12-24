#[path = "replay_evidence/live.rs"]
pub(crate) mod live;
#[path = "replay_evidence/recovery.rs"]
pub mod recovery;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalKind {
    Done,
    Error,
}
