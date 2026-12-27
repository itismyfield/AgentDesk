#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreUnverified {
    NoPeer,
    PlatformUnsupported,
    ProcessUnreadable,
}
