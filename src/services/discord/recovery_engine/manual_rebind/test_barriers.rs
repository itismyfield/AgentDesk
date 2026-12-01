//! Synchronization barriers for manual-rebind races in test and `test-support` builds.

#[cfg(any(test, feature = "test-support"))]
use std::sync::{Mutex, OnceLock};

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone)]
pub(crate) struct PostAdoptionClaimBarrier {
    pub(crate) reached: std::sync::Arc<tokio::sync::Barrier>,
    pub(crate) resume: std::sync::Arc<tokio::sync::Barrier>,
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone)]
pub(crate) struct EpisodeAuthorityHeldBarrier {
    pub(crate) reached: std::sync::Arc<tokio::sync::Barrier>,
    pub(crate) resume: std::sync::Arc<tokio::sync::Barrier>,
}

#[cfg(any(test, feature = "test-support"))]
fn post_adoption_claim_barrier_slot() -> &'static Mutex<Option<PostAdoptionClaimBarrier>> {
    static SLOT: OnceLock<Mutex<Option<PostAdoptionClaimBarrier>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

#[cfg(any(test, feature = "test-support"))]
fn episode_authority_held_barrier_slot() -> &'static Mutex<Option<EpisodeAuthorityHeldBarrier>> {
    static SLOT: OnceLock<Mutex<Option<EpisodeAuthorityHeldBarrier>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

#[cfg(test)] // cfg-test-in-crate: allow only this crate's own tests use it
pub struct PostAdoptionClaimBarrierGuard(Option<PostAdoptionClaimBarrier>);

#[cfg(test)] // cfg-test-in-crate: allow only this crate's own tests use it
pub struct EpisodeAuthorityHeldBarrierGuard(Option<EpisodeAuthorityHeldBarrier>);

#[cfg(any(test, feature = "test-support"))]
impl Drop for PostAdoptionClaimBarrierGuard {
    fn drop(&mut self) {
        *post_adoption_claim_barrier_slot()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = self.0.take();
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for EpisodeAuthorityHeldBarrierGuard {
    fn drop(&mut self) {
        *episode_authority_held_barrier_slot()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = self.0.take();
    }
}

#[cfg(test)] // cfg-test-in-crate: allow only this crate's own tests use it
pub fn install_post_adoption_claim_barrier(
    barrier: PostAdoptionClaimBarrier,
) -> PostAdoptionClaimBarrierGuard {
    let previous = post_adoption_claim_barrier_slot()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .replace(barrier);
    PostAdoptionClaimBarrierGuard(previous)
}

#[cfg(test)] // cfg-test-in-crate: allow only this crate's own tests use it
pub fn install_episode_authority_held_barrier(
    barrier: EpisodeAuthorityHeldBarrier,
) -> EpisodeAuthorityHeldBarrierGuard {
    let previous = episode_authority_held_barrier_slot()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .replace(barrier);
    EpisodeAuthorityHeldBarrierGuard(previous)
}

#[cfg(any(test, feature = "test-support"))]
pub(super) async fn await_post_adoption_claim_barrier() {
    let barrier = post_adoption_claim_barrier_slot()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone();
    if let Some(barrier) = barrier {
        barrier.reached.wait().await;
        barrier.resume.wait().await;
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(super) async fn await_episode_authority_held_barrier() {
    let barrier = episode_authority_held_barrier_slot()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone();
    if let Some(barrier) = barrier {
        barrier.reached.wait().await;
        barrier.resume.wait().await;
    }
}
