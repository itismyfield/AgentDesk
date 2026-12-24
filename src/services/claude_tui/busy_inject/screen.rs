#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Ready,
    Blocked,
    ActiveTurn,
    Gone,
    Unknown,
}
