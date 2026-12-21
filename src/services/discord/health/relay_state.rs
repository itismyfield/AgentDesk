pub mod coord;

pub mod lease;
use crate::services::cluster::stream_relay::source_read_proof::SourceCertificate;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
#[derive(Default)]
pub struct FrontierResetState {
    incarnation: u64,
    active_mutations: usize,
    certificate: Option<SourceCertificate>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RelayFrontierToken {
    pub reset_incarnation: u64,
    pub committed_offset: u64,
}
#[cfg(all(any(test, feature = "test-support"), unix))]
#[derive(Debug, PartialEq, Eq)]
pub enum FrontierPublication {
    Published,
    Preserved,
    Unmeasured,
}

impl FrontierResetState {
    pub fn admit_mutation(
        &mut self,
        token: RelayFrontierToken,
        confirmed_end_offset: &AtomicU64,
    ) -> bool {
        if self.incarnation != token.reset_incarnation
            || confirmed_end_offset.load(Ordering::Acquire) != token.committed_offset
        {
            return false;
        }
        self.active_mutations += 1;
        true
    }
    pub fn admit_incarnation(&mut self, reset_incarnation: u64) -> bool {
        if self.incarnation != reset_incarnation {
            return false;
        }
        self.active_mutations += 1;
        true
    }
    pub fn release_mutation(&mut self) {
        self.active_mutations -= 1;
    }

    pub fn advance_untyped_frontier(
        &mut self,
        end: u64,
        generation: Option<i64>,
        confirmed_end_offset: &AtomicU64,
        confirmed_end_generation_mtime_ns: &AtomicI64,
        before_generation: impl FnOnce(),
    ) -> u64 {
        let current = confirmed_end_offset.load(Ordering::Acquire);
        if current < end {
            self.certificate.take();
            confirmed_end_offset.store(end, Ordering::Release);
            if let Some(generation) = generation {
                before_generation();
                confirmed_end_generation_mtime_ns.store(generation, Ordering::Release);
            }
        }
        current.max(end)
    }

    pub fn frontier_token(
        &mut self,
        confirmed_end_offset: &AtomicU64,
        confirmed_end_generation_mtime_ns: &AtomicI64,
    ) -> RelayFrontierToken {
        let committed_offset = confirmed_end_offset.load(Ordering::Acquire);
        let generation = confirmed_end_generation_mtime_ns.load(Ordering::Acquire);
        if self.certificate.as_ref().is_some_and(|certificate| {
            !certificate.matches(committed_offset, generation, self.incarnation)
        }) {
            self.certificate.take();
        }
        RelayFrontierToken {
            reset_incarnation: self.incarnation,
            committed_offset,
        }
    }

    pub fn reset_confirmed_frontier_with_generation(
        &mut self,
        expected_offset: u64,
        new_offset: u64,
        generation: Option<i64>,
        confirmed_end_offset: &AtomicU64,
        confirmed_end_generation_mtime_ns: &AtomicI64,
        before_generation: impl FnOnce(),
    ) -> bool {
        debug_assert!(new_offset < expected_offset);
        if self.active_mutations != 0 {
            return false;
        }
        let reset = confirmed_end_offset
            .compare_exchange(
                expected_offset,
                new_offset,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok();
        if reset {
            self.incarnation = self.incarnation.wrapping_add(1);
            self.certificate.take();
            if let Some(generation) = generation {
                before_generation();
                confirmed_end_generation_mtime_ns.store(generation, Ordering::Release);
            }
        }
        reset
    }

    #[cfg(all(any(test, feature = "test-support"), unix))]
    pub fn publish_confirmed_for_tests(
        &mut self,
        end: u64,
        generation: i64,
        certificate: Option<SourceCertificate>,
        confirmed_end_offset: &AtomicU64,
        confirmed_end_generation_mtime_ns: &AtomicI64,
    ) -> FrontierPublication {
        let current = confirmed_end_offset.load(Ordering::Acquire);
        if self.certificate.as_ref().is_some_and(|certificate| {
            !certificate.matches(
                current,
                confirmed_end_generation_mtime_ns.load(Ordering::Acquire),
                self.incarnation,
            )
        }) {
            self.certificate.take();
        }
        if end < current {
            return if self.certificate.is_some() {
                FrontierPublication::Preserved
            } else {
                FrontierPublication::Unmeasured
            };
        }
        if current < end {
            self.certificate.take();
            confirmed_end_offset.store(end, Ordering::Release);
            confirmed_end_generation_mtime_ns.store(generation, Ordering::Release);
        }
        let current_generation = confirmed_end_generation_mtime_ns.load(Ordering::Acquire);
        if let Some(certificate) = certificate
            .filter(|certificate| certificate.matches(end, current_generation, self.incarnation))
        {
            self.certificate = Some(certificate);
            FrontierPublication::Published
        } else {
            FrontierPublication::Unmeasured
        }
    }

    #[cfg(all(any(test, feature = "test-support"), unix))]
    pub fn frontier_tuple_for_tests(
        &self,
        confirmed_end_offset: &AtomicU64,
        generation: &AtomicI64,
    ) -> (u64, i64, u64, bool) {
        (
            confirmed_end_offset.load(Ordering::Acquire),
            generation.load(Ordering::Acquire),
            self.incarnation,
            self.certificate.is_some(),
        )
    }
}
