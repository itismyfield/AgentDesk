//! One authenticated native prefix with the analysis of its last input. The memo lives and dies
//! with the seed, so a reopened source never answers from an older file.
use super::super::super::input_facts::native::{
    Barrier, Evidence, MembershipReceipt, Projection, Registration, registrations_fingerprint,
    terminal::RawWitness,
};
use crate::services::tui_o::shadow::CapturedRecord;
use std::sync::{Arc, Mutex};

pub(super) type Analyzed = Result<(Vec<Evidence>, Vec<Barrier>, Vec<MembershipReceipt>), String>;

#[derive(PartialEq)]
struct Key {
    through: u64,
    registrations: Arc<[u8]>,
    raw: Option<RawWitness>,
}

/// Which registrations of a snapshot a stamp spells: those observed from this source, or those
/// a channel's reply anchors settle over.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Use {
    Observed,
    Anchored,
}

/// One registry generation as a port names it. A history's revision is drawn from one process-
/// wide counter on every load and publication, so equal non-empty revisions name equal
/// registrations; a snapshot without revisions has no generation and is always spelled again.
#[derive(Clone, PartialEq)]
pub(super) struct Generation {
    revisions: Vec<u64>,
    channel: u64,
    devices: Vec<u64>,
    used: Use,
}

impl Generation {
    pub(super) fn of(revisions: &[u64], channel: u64, devices: &[u64], used: Use) -> Option<Self> {
        (!revisions.is_empty()).then(|| Self {
            revisions: revisions.to_vec(),
            channel,
            devices: devices.to_vec(),
            used,
        })
    }
}

/// The registrations' spelling, the analysis key, and their fingerprint.
#[derive(Clone)]
pub(super) struct Stamp {
    pub(super) spelled: Option<Arc<[u8]>>,
    pub(super) fingerprint: String,
}

#[derive(Default)]
struct Memo {
    kept: Option<(Key, Analyzed)>,
    stamped: [Option<(Generation, Stamp)>; 2],
    /// Inputs reduced through this seed, for the cost tests.
    #[cfg(any(test, feature = "test-support"))]
    reduced: usize,
    /// Registration lists spelled and fingerprinted through this seed, for the cost tests.
    #[cfg(any(test, feature = "test-support"))]
    stamps: usize,
}

pub(super) struct Seed {
    projection: Result<Projection, String>,
    memo: Mutex<Memo>,
    pub(super) quiet: Option<super::QuietOffer>,
}

impl Seed {
    pub(super) fn new(projection: Result<Projection, String>) -> Self {
        Self {
            projection,
            memo: Mutex::default(),
            quiet: None,
        }
    }

    pub(super) fn projection(&self) -> Result<&Projection, String> {
        self.projection.as_ref().map_err(Clone::clone)
    }

    /// A record the prefix cannot take ends the seed until its source is reopened.
    pub(super) fn append(&mut self, record: &CapturedRecord) {
        if let Ok(projection) = &mut self.projection
            && let Err(error) = projection.append(record)
        {
            self.projection = Err(error);
        }
    }

    /// The registrations' spelling and fingerprint, computed once per registry generation: an
    /// idle source observed on every tick serializes and hashes them only when a registry moves.
    pub(super) fn stamp(
        &self,
        generation: Option<Generation>,
        registrations: &[Registration],
    ) -> Result<Stamp, String> {
        let mut memo = self.memo.lock().unwrap_or_else(|e| e.into_inner());
        let slot = generation.as_ref().map_or(0, |g| g.used as usize);
        if let Some(generation) = &generation
            && let Some((kept, stamp)) = &memo.stamped[slot]
            && kept == generation
        {
            return Ok(stamp.clone());
        }
        #[cfg(any(test, feature = "test-support"))]
        {
            memo.stamps += 1;
        }
        let stamp = Stamp {
            spelled: spelled(registrations).map(Arc::from),
            fingerprint: registrations_fingerprint(registrations)?,
        };
        if let Some(generation) = generation {
            memo.stamped[slot] = Some((generation, stamp.clone()));
        }
        Ok(stamp)
    }

    /// The closed analysis and receipt candidates, reduced once per input: they are a function
    /// of the prefix, every registration field in order (`spelled`, from [`Self::stamp`]) and the
    /// whole raw witness.
    pub(super) fn analyzed(
        &self,
        registrations: &[Registration],
        spelled: Option<Arc<[u8]>>,
        raw: Option<&RawWitness>,
    ) -> Analyzed {
        let projection = self.projection()?;
        let reduce = || -> Analyzed {
            let analysis = projection.analyze_closed(registrations, raw)?;
            let receipts = projection.receipts(registrations);
            Ok((analysis.evidence, analysis.barriers, receipts))
        };
        let Some(registrations) = spelled else {
            return reduce();
        };
        let key = Key {
            through: projection.through(),
            registrations,
            raw: raw.cloned(),
        };
        let mut memo = self.memo.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((kept, analyzed)) = &memo.kept
            && *kept == key
        {
            return analyzed.clone();
        }
        #[cfg(any(test, feature = "test-support"))]
        {
            memo.reduced += 1;
        }
        let analyzed = reduce();
        memo.kept = Some((key, analyzed.clone()));
        analyzed
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn reduced(&self) -> usize {
        self.memo.lock().unwrap_or_else(|e| e.into_inner()).reduced
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn stamps(&self) -> usize {
        self.memo.lock().unwrap_or_else(|e| e.into_inner()).stamps
    }
}

/// Every field of every registration in order, as it is stored. Derived equality would fold
/// path spellings that a barrier digest tells apart, and serialization alone skips derived fields.
fn spelled(registrations: &[Registration]) -> Option<Vec<u8>> {
    let fields: Vec<_> = registrations
        .iter()
        .map(|registration| {
            let Registration {
                namespace,
                ticket,
                frame_hash,
                devices,
                exact_frame_hash,
                receipts,
                candidate,
                not_sent,
                barrier,
            } = registration;
            (
                namespace,
                ticket,
                frame_hash,
                exact_frame_hash,
                receipts,
                candidate,
                not_sent,
                barrier,
                devices,
            )
        })
        .collect();
    serde_json::to_vec(&fields).ok()
}

#[cfg(test)]
#[path = "observe_memo_tests.rs"]
mod tests;
