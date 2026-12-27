#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreUnverified {
    NoPeer,
    VersionNotVerified,
    PlatformUnsupported,
    ProcessUnreadable,
    ProcessChanged,
    ServerChanged,
}
