pub mod file;
pub mod peer;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unverified {
    Peer,
    Unsupported,
    Ambiguous,
    File,
    Changed,
    Identity,
    #[cfg(target_os = "macos")]
    ImageChangedSinceStart,
    #[cfg(target_os = "macos")]
    ImageTimeAmbiguous,
    #[cfg(target_os = "macos")]
    ImageFilesystemUnsupported,
    #[cfg(target_os = "macos")]
    ImageLayoutUnsupported,
}
