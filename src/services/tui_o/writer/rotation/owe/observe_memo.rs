//! One authenticated native prefix with the analysis of its last input. The memo lives and dies
//! with the seed, so a reopened source never answers from an older file.
use super::super::super::input_facts::native::{
    Barrier, Evidence, MembershipReceipt, Projection, Registration, registrations_fingerprint,
    terminal::RawWitness,
};
use super::super::super::input_notices::NoticeOrigin;
use super::{BindingEvent, BindingEvents, BindingRecord, BindingTarget, Sources};
use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider, SourceId, SourceRange};
use std::collections::{HashMap, HashSet};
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
    origins: Option<(u64, Origins)>,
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

#[derive(Default)]
struct Origins {
    first: Option<(String, String)>,
    latest: Option<(String, String)>,
    targets: HashMap<String, HashMap<String, u64>>,
}

impl Origins {
    fn for_source(
        events: &[BindingEvent],
        channel: u64,
        provider: ShadowProvider,
        source: &SourceId,
    ) -> Self {
        let own = events
            .iter()
            .filter(|e| e.channel_id == channel && e.provider == provider);
        let resolves: HashSet<_> = own
            .clone()
            .filter_map(|e| match &e.record {
                BindingRecord::Resolved {
                    resolves_seq,
                    source: bound,
                } if bound == source => Some(*resolves_seq),
                _ => None,
            })
            .collect();
        let mut origins = Self::default();
        let mut latest = None;
        for event in own {
            let BindingRecord::Bound { new, .. } = &event.record else {
                continue;
            };
            latest = Some(event);
            let attached = match new {
                BindingTarget::Source(bound) => bound == source,
                BindingTarget::Pending { .. } => resolves.contains(&event.seq),
            };
            if !attached
                || event.seq == 0
                || event.tmux_session.trim().is_empty()
                || event.execution_nonce.trim().is_empty()
            {
                continue;
            }
            origins
                .first
                .get_or_insert_with(|| (event.tmux_session.clone(), event.execution_nonce.clone()));
            origins
                .targets
                .entry(event.tmux_session.clone())
                .or_default()
                .entry(event.execution_nonce.clone())
                .or_insert(event.seq);
        }
        origins.latest =
            latest.map(|event| (event.tmux_session.clone(), event.execution_nonce.clone()));
        origins
    }

    fn origin(
        &self,
        source: &SourceId,
        record: &CapturedRecord,
        lookup: Lookup<'_>,
    ) -> Option<NoticeOrigin> {
        let (owner, nonce) = match lookup {
            Lookup::First => self.first.as_ref()?,
            Lookup::Latest => self.latest.as_ref()?,
            Lookup::Ticket(target) => {
                return self.named(
                    source,
                    record,
                    target["owner"].as_str()?,
                    target["execution_nonce"].as_str()?,
                );
            }
        };
        self.named(source, record, owner, nonce)
    }

    fn named(
        &self,
        source: &SourceId,
        record: &CapturedRecord,
        owner: &str,
        nonce: &str,
    ) -> Option<NoticeOrigin> {
        let binding_seq = *self.targets.get(owner)?.get(nonce)?;
        Some(NoticeOrigin {
            record: SourceRange {
                source: source.clone(),
                start: record.start,
                end: record.end,
            },
            logical_session: owner.to_owned(),
            binding_seq,
            execution_nonce: nonce.to_owned(),
        })
    }
}

#[derive(Default)]
pub(super) struct OfferLog {
    tail: Option<u64>,
    events: Vec<BindingEvent>,
}

impl<B: BindingEvents> Sources<B> {
    pub(super) fn native_tail(&self) -> u64 {
        if self.notice.has_changed().is_err() {
            u64::MAX
        } else {
            *self.notice.borrow()
        }
    }

    pub(super) fn native_origin(
        &self,
        log: &mut OfferLog,
        source: &SourceId,
        record: &CapturedRecord,
        lookup: Lookup<'_>,
    ) -> Result<NoticeOrigin, String> {
        let seed = self
            .native
            .as_ref()
            .and_then(|n| n.seeds.get(source))
            .ok_or("native prefix absent")?;
        let tail = self.native_tail();
        let missing = "native ticket binding is missing";
        {
            let mut memo = seed.memo.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((at, origins)) = &memo.origins
                && *at == tail
            {
                return origins
                    .origin(source, record, lookup)
                    .ok_or_else(|| missing.into());
            }
            memo.origins = None;
        }
        if log.tail != Some(tail) {
            log.tail = None;
            log.events = self.bindings.binding_events_since(self.channel, 0)?;
            log.tail = (tail != u64::MAX).then_some(tail);
        }
        let origins = Origins::for_source(&log.events, self.channel, self.provider, source);
        let origin = origins.origin(source, record, lookup).ok_or(missing)?;
        if tail != u64::MAX && self.native_tail() == tail {
            seed.memo.lock().unwrap_or_else(|e| e.into_inner()).origins = Some((tail, origins));
        }
        Ok(origin)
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
