#![warn(dead_code, unused_imports)]

pub mod boot_grants;
mod cache;
pub(crate) mod checker;
pub mod diagnostics;
pub mod durable;
pub mod file;
pub mod grant_store;
pub mod peer;
pub mod permit;
mod types;
mod witness_codec;

pub use cache::{ProofCache, explicit_false};
pub use types::{NextRestartProof, StartupProof};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unverified {
    Peer,
    Unsupported,
    Ambiguous,
    File,
    Changed,
    ResumeEnabled,
    ConfigInvalid,
    Checker,
    Timeout,
    Diagnostics,
    Identity,
    #[cfg(target_os = "macos")]
    ImageChangedSinceStart,
    #[cfg(target_os = "macos")]
    ImageTimeAmbiguous,
    #[cfg(target_os = "macos")]
    ImageFilesystemUnsupported,
    #[cfg(target_os = "macos")]
    ImageLayoutUnsupported,
    Cache,
}

pub trait PeerSource: Send + Sync {
    fn snapshot(&self) -> Result<peer::PeerSnapshot, Unverified>;
}

#[async_trait::async_trait]
pub trait ConfigChecker: Send + Sync {
    async fn check(&self, peer: &peer::PeerSnapshot) -> Result<(), Unverified>;
}

pub struct LocalChecker;

#[async_trait::async_trait]
impl ConfigChecker for LocalChecker {
    async fn check(&self, peer: &peer::PeerSnapshot) -> Result<(), Unverified> {
        checker::run(peer).await
    }
}

#[cfg(all(test, unix))]
#[path = "proof_tests.rs"]
mod tests;
