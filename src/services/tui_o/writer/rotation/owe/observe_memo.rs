use super::super::super::input_facts::native::{
    Barrier, Evidence, MembershipReceipt, Projection, Registration, Running,
    registrations_fingerprint, terminal::RawWitness,
};
use crate::services::tui_o::shadow::{
    CapturedRecord, ShadowProvider, SourceBinding, SourceId,
    capture::{Fingerprint, SourceCapture},
};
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

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Use {
    Observed,
    Anchored,
}

#[derive(PartialEq)]
struct Generation {
    revisions: Vec<u64>,
    channel: u64,
    devices: Vec<u64>,
}

#[derive(Clone)]
pub(super) struct Stamp {
    pub(super) spelled: Option<Arc<[u8]>>,
    pub(super) fingerprint: String,
    pub(super) registrations: Arc<[Registration]>,
}

#[derive(Default)]
struct Memo {
    kept: [Option<(Key, Analyzed)>; 2],
    stamped: [Option<(Generation, Stamp)>; 2],
    #[cfg(any(test, feature = "test-support"))]
    reduced: usize,
}

pub(super) struct Seed {
    projection: Result<Arc<Projection>, String>,
    memo: Mutex<Memo>,
    pub(super) origins: Mutex<Option<super::OriginMemo>>,
    pub(super) quiet: Option<super::QuietOffer>,
    pub(super) saved: Arc<tokio::sync::Mutex<u64>>,
}

fn failed_openers(ends: &[(SourceId, u64)], source: &SourceId) -> Vec<u64> {
    let same = crate::services::tui_o::shadow::capture::same_file;
    ends.iter()
        .filter(|(ended, _)| same(ended, source))
        .map(|(_, opener)| *opener)
        .collect()
}

impl super::NativeSources {
    pub(super) fn prepare(
        &self,
        channel_id: u64,
        provider: ShadowProvider,
        cursor: &super::super::Cursor,
    ) -> impl FnOnce() -> std::io::Result<(SourceCapture, Seed)> + use<> {
        let binding = SourceBinding {
            channel_id,
            provider,
            source: cursor.source.clone(),
        };
        let through = cursor.captured_through;
        let hash = cursor.prefix_hash.clone();
        let failed = failed_openers(&self.failed_openers, &cursor.source);
        move || {
            let (capture, projection) =
                Projection::reopen_with_failures(binding, through, &hash, failed)?;
            Ok((capture, Seed::new(projection)))
        }
    }

    pub(super) fn install(&mut self, source: &SourceId, seed: Seed) {
        self.deferred.remove(source);
        self.anchors.track(source);
        self.seeds.insert(source.clone(), seed);
        self.source_revision = self.source_revision.wrapping_add(1);
        self.measure();
    }
}

impl Seed {
    pub(super) fn new(projection: Result<Projection, String>) -> Self {
        Self {
            projection: projection.map(Arc::new),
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
        self.projection.as_deref().map_err(Clone::clone)
    }

    pub(super) fn closed_through(&self) -> u64 {
        self.projection().map_or(0, Projection::closed_through)
    }

    pub(super) fn append(&mut self, record: &CapturedRecord) {
        if let Ok(projection) = &mut self.projection
            && let Err(error) = Arc::get_mut(projection)
                .expect("exclusive writer")
                .append(record)
        {
            self.invalidate_offer();
            self.projection = Err(error);
        }
    }

    pub(super) fn install_failures(&mut self, ends: &[(SourceId, u64)], source: &SourceId) -> bool {
        let openers = failed_openers(ends, source);
        let closed = (self.projection.as_mut()).is_ok_and(|p| {
            Arc::get_mut(p)
                .expect("exclusive writer")
                .install_failures(openers)
        });
        if closed {
            self.invalidate_offer();
            self.memo = Mutex::default();
        }
        closed
    }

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

    pub(super) async fn analyzed(
        &self,
        source: &SourceId,
        registrations: Arc<[Registration]>,
        spelled: Option<Arc<[u8]>>,
        raw: Option<&RawWitness>,
        current: impl FnOnce() -> bool,
    ) -> Analyzed {
        let projection = self.projection.as_ref().map_err(Clone::clone)?;
        let key = spelled.map(|registrations| Key {
            through: projection.through(),
            registrations,
            raw: raw.cloned(),
        });
        let slot = usize::from(raw.is_some());
        let mut receipts = None;
        if let Some(key) = &key {
            let memo = self.memo.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((kept, analyzed)) = &memo.kept[slot]
                && kept == key
            {
                let result = analyzed.clone();
                drop(memo);
                if !current() {
                    return Err("native observation superseded".into());
                }
                return result;
            }
            if let Some((kept, Ok(analyzed))) = &memo.kept[1 - slot]
                && kept.through == key.through
                && kept.registrations == key.registrations
            {
                receipts = Some(analyzed.3.clone());
            }
        }
        let before = Fingerprint::path(source).ok();
        let projection = Arc::clone(projection);
        let raw = raw.cloned();
        let analyzed = tokio::task::spawn_blocking(move || -> Analyzed {
            let mut analysis = projection.analyze_for_settlement(&registrations, raw.as_ref())?;
            let receipts = receipts.unwrap_or_else(|| projection.receipts(&registrations));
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
        })
        .await
        .map_err(|error| error.to_string())?;
        if !current() || before != Fingerprint::path(source).ok() {
            return Err("native observation superseded".into());
        }
        if let Some(key) = key {
            let mut memo = self.memo.lock().unwrap_or_else(|e| e.into_inner());
            #[cfg(any(test, feature = "test-support"))]
            {
                memo.reduced += 1;
            }
            memo.kept[slot] = Some((key, analyzed.clone()));
        }
        analyzed
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn reduced(&self) -> usize {
        self.memo.lock().unwrap_or_else(|e| e.into_inner()).reduced
    }
}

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
