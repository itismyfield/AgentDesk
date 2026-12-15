//! One authenticated native prefix with the analysis of its last input. The memo lives and dies
//! with the seed, so a reopened source never answers from an older file.
use super::super::super::input_facts::native::{
    Barrier, Evidence, MembershipReceipt, Projection, Registration, registrations_fingerprint,
    terminal::RawWitness,
};
use crate::services::tui_o::shadow::{BindingOrigins, CapturedRecord};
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
}

#[derive(Default)]
struct Memo {
    origins: Option<(u64, BindingOrigins)>,
    kept: Option<(Key, Analyzed)>,
    stamped: [Option<(Generation, Stamp)>; 2],
    /// Inputs reduced through this seed, for the cost tests.
    #[cfg(any(test, feature = "test-support"))]
    reduced: usize,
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

    pub(super) fn invalidate_offer(&mut self) {
        self.quiet = None;
        self.memo
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .origins = None;
    }

    pub(super) fn projection(&self) -> Result<&Projection, String> {
        self.projection.as_ref().map_err(Clone::clone)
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

    /// The stamp of `registrations`, computed once per registry generation of a channel's
    /// devices; a snapshot without revisions has no generation and is stamped every time.
    pub(super) fn stamp<'a>(
        &self,
        used: Use,
        (revisions, channel, devices): (&[u64], u64, &[u64]),
        registrations: impl FnOnce() -> &'a [Registration],
    ) -> Result<Stamp, String> {
        let generation = (!revisions.is_empty()).then(|| Generation {
            revisions: revisions.to_vec(),
            channel,
            devices: devices.to_vec(),
        });
        let mut memo = self.memo.lock().unwrap_or_else(|e| e.into_inner());
        let slot = &mut memo.stamped[used as usize];
        if let Some(generation) = &generation
            && let Some((kept, stamp)) = slot
            && kept == generation
        {
            return Ok(stamp.clone());
        }
        let registrations = registrations();
        let stamp = Stamp {
            spelled: (used == Use::Observed)
                .then(|| spelled(registrations).map(Arc::from))
                .flatten(),
            fingerprint: registrations_fingerprint(registrations)?,
        };
        if let Some(generation) = generation {
            *slot = Some((generation, stamp.clone()));
        }
        Ok(stamp)
    }

    /// The closed analysis and receipt candidates, reduced once per input: they are a function
    /// of the prefix, every registration field in order (`spelled`, from [`Self::stamp`]) and the
    /// whole raw witness.
    pub(super) fn analyzed<'a>(
        &self,
        registrations: impl FnOnce() -> &'a [Registration],
        spelled: Option<Arc<[u8]>>,
        raw: Option<&RawWitness>,
    ) -> Analyzed {
        let projection = self.projection()?;
        let reduce = || -> Analyzed {
            let registrations = registrations();
            let analysis = projection.analyze_for_settlement(registrations, raw)?;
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

    pub(super) fn origin<T>(
        &self,
        lookup: Lookup<'_>,
        tail: impl Fn() -> u64,
        fold: impl FnOnce(u64) -> Result<BindingOrigins, String>,
        attach: impl FnOnce((String, String, u64)) -> T,
    ) -> Result<T, String> {
        let at = tail();
        let missing = "native ticket binding is missing";
        let project = |origins: &BindingOrigins| binding_identity(origins, lookup).map(attach);
        let mut memo = self.memo.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((kept, origins)) = &memo.origins
            && *kept == at
        {
            return project(origins).ok_or_else(|| missing.into());
        }
        memo.origins = None;
        drop(memo);
        let origins = fold(at)?;
        let origin = project(&origins).ok_or(missing)?;
        if at != u64::MAX && tail() == at {
            self.memo.lock().unwrap_or_else(|e| e.into_inner()).origins = Some((at, origins));
        }
        Ok(origin)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn reduced(&self) -> usize {
        self.memo.lock().unwrap_or_else(|e| e.into_inner()).reduced
    }
}

pub(super) enum Lookup<'a> {
    First,
    Ticket(&'a serde_json::Value),
    Latest,
}

fn binding_identity(origins: &BindingOrigins, lookup: Lookup<'_>) -> Option<(String, String, u64)> {
    fn pair(owned: &(String, String)) -> (&str, &str) {
        (&owned.0, &owned.1)
    }
    let (owner, nonce) = match lookup {
        Lookup::First => pair(origins.first.as_ref()?),
        Lookup::Latest => pair(origins.latest.as_ref()?),
        Lookup::Ticket(target) => (
            target["owner"].as_str()?,
            target["execution_nonce"].as_str()?,
        ),
    };
    let seq = *origins.targets.get(owner)?.get(nonce)?;
    Some((owner.to_owned(), nonce.to_owned(), seq))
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
