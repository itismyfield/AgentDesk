//! One authenticated native prefix with the analysis of its last input. The memo lives and dies
//! with the seed, so a reopened source never answers from an older file.
use super::super::super::input_facts::native::{
    Barrier, Evidence, MembershipReceipt, Projection, Registration, Running,
    registrations_fingerprint, terminal::RawWitness,
};
use crate::services::tui_o::shadow::CapturedRecord;
use std::sync::{Arc, Mutex};

pub(super) type Analyzed = Result<
    (
        Vec<Evidence>,
        Vec<Running>,
        Vec<Barrier>,
        Vec<MembershipReceipt>,
    ),
    String,
>;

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

/// A registry generation: revisions come from one process-wide counter on every load and
/// publication, so equal non-empty revisions name equal registrations.
#[derive(PartialEq)]
struct Generation {
    revisions: Vec<u64>,
    channel: u64,
    devices: Vec<u64>,
}

/// The registrations' fingerprint and, for observation only, their spelling as the analysis key.
#[derive(Clone)]
pub(super) struct Stamp {
    pub(super) spelled: Option<Arc<[u8]>>,
    pub(super) fingerprint: String,
    pub(super) registrations: Arc<[Registration]>,
}

#[derive(Default)]
struct Memo {
    kept: Option<(Key, Analyzed)>,
    stamped: [Option<(Generation, Stamp)>; 2],
    /// Inputs reduced through this seed, for the cost tests.
    #[cfg(any(test, feature = "test-support"))]
    reduced: usize,
}

pub(super) struct Seed {
    projection: Result<Projection, String>,
    memo: Mutex<Memo>,
    pub(super) origins: Mutex<Option<super::OriginMemo>>,
    pub(super) quiet: Option<super::QuietOffer>,
    pub(super) saved: Arc<tokio::sync::Mutex<u64>>,
}

impl Seed {
    pub(super) fn new(projection: Result<Projection, String>) -> Self {
        Self {
            projection,
            memo: Mutex::default(),
            origins: Mutex::default(),
            quiet: None,
            saved: Arc::default(),
        }
    }

    pub(super) fn invalidate_offer(&mut self) {
        self.quiet = None;
        self.origins = Mutex::default();
    }

    pub(super) fn projection(&self) -> Result<&Projection, String> {
        self.projection.as_ref().map_err(Clone::clone)
    }

    pub(super) fn closed_through(&self) -> u64 {
        self.projection().map_or(0, Projection::closed_through)
    }

    /// A record the prefix cannot take ends the seed until its source is reopened.
    pub(super) fn append(&mut self, record: &CapturedRecord) {
        if let Ok(projection) = &mut self.projection
            && let Err(error) = projection.append(record)
        {
            self.invalidate_offer();
            self.projection = Err(error);
        }
    }

    pub(super) fn install_failures(&mut self, openers: Vec<u64>) -> bool {
        let closed = (self.projection.as_mut()).is_ok_and(|p| p.install_failures(openers));
        if closed {
            self.invalidate_offer();
            self.memo = Mutex::default();
        }
        closed
    }

    /// The stamp of `registrations`, computed once per registry generation of a channel's
    /// devices; a snapshot without revisions has no generation and is stamped every time.
    pub(super) fn stamp_prepared(
        &self,
        used: Use,
        (revisions, channel, devices): (&[u64], u64, &[u64]),
        registrations: impl FnOnce() -> Vec<Registration>,
    ) -> Result<Stamp, String> {
        let mut memo = self.memo.lock().unwrap_or_else(|e| e.into_inner());
        let slot = &mut memo.stamped[used as usize];
        if !revisions.is_empty()
            && let Some((kept, stamp)) = slot
            && kept.revisions.as_slice() == revisions
            && kept.channel == channel
            && kept.devices.as_slice() == devices
        {
            return Ok(stamp.clone());
        }
        let registrations = registrations();
        let stamp = Stamp {
            spelled: (used == Use::Observed)
                .then(|| spelled(&registrations).map(Arc::from))
                .flatten(),
            fingerprint: registrations_fingerprint(&registrations)?,
            registrations: registrations.into(),
        };
        if !revisions.is_empty() {
            *slot = Some((
                Generation {
                    revisions: revisions.to_vec(),
                    channel,
                    devices: devices.to_vec(),
                },
                stamp.clone(),
            ));
        }
        Ok(stamp)
    }

    pub(super) fn analyzed<'a>(
        &self,
        registrations: impl FnOnce() -> &'a [Registration],
        spelled: Option<Arc<[u8]>>,
        raw: Option<&RawWitness>,
    ) -> Analyzed {
        let projection = self.projection()?;
        let reduce = || -> Analyzed {
            let registrations = registrations();
            let mut analysis = projection.analyze_for_settlement(registrations, raw)?;
            let receipts = projection.receipts(registrations);
            let ready =
                |ns: &str, ticket: &_| receipts.iter().all(|r| r.identity() != (ns, ticket));
            analysis.evidence.retain(|e| ready(&e.namespace, &e.ticket));
            analysis.barriers.retain(|b| ready(&b.namespace, &b.ticket));
            Ok((
                analysis.evidence,
                analysis.running,
                analysis.barriers,
                receipts,
            ))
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
}

/// Every field of every registration in order, as it is stored. Derived equality would fold
/// path spellings that a barrier digest tells apart, and serialization alone skips derived fields.
fn spelled(registrations: &[Registration]) -> Option<Vec<u8>> {
    let fields: Vec<_> = registrations
        .iter()
        .map(|registration| {
            let super::super::super::input_facts::native::EvidenceRegistration {
                namespace,
                ticket,
                frame_hash,
                devices,
                exact_frame_hash,
                receipts,
                candidate,
                not_sent,
                barrier,
                ..
            } = &**registration;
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
