#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionLiveness {
    Alive,
    Missing,
    Unknown,
    ProbeFailed,
}
