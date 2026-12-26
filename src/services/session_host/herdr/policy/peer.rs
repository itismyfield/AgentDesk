use super::super::provenance;
use super::Unverified;
use super::file::{self, FileToken};

#[path = "loaded_image.rs"]
mod loaded_image;

pub fn verify_current_image(checker: &FileToken) -> Result<(), Unverified> {
    let pid = std::process::id();
    let start = provenance::process_start(pid).map_err(|_| Unverified::Peer)?;
    #[cfg(target_os = "macos")]
    let generation = || {
        let (stream, _peer) =
            std::os::unix::net::UnixStream::pair().map_err(|_| Unverified::Peer)?;
        provenance::socket_peer_token(&stream)
            .filter(|token| token.pid == pid)
            .ok_or(Unverified::Changed)
    };
    #[cfg(target_os = "macos")]
    let before = Some(generation()?);
    #[cfg(not(target_os = "macos"))]
    let before = None;
    let loaded = loaded_image::for_process(pid, &start, before.as_ref())?;
    #[cfg(target_os = "macos")]
    if Some(generation()?) != before {
        return Err(Unverified::Changed);
    }
    if !loaded.matches(checker) {
        return Err(Unverified::Identity);
    }
    checker.fast_unchanged()
}

#[cfg(target_os = "macos")]
pub fn verify_current_release_image(checker: &FileToken) -> Result<(), Unverified> {
    if !loaded_image::for_current_release()?.matches(checker) {
        return Err(Unverified::Identity);
    }
    checker.fast_unchanged()
}

#[cfg(all(test, unix))]
#[path = "peer_current_image_tests.rs"]
mod current_image_tests;
