//! Native evidence results kept per settlement item and revisions kept per channel: a write to one
//! channel's registrations leaves every other channel's derived results and revision as they were.
//! Open stored barriers are checked for every channel, so they count in every channel's revision.
use super::*;
use std::collections::{HashMap, HashSet};

pub(super) type Item<'a> = (&'a Registration, Option<&'a Entry>, &'a native::Settlement);
type Derived = Result<native::EvidenceRegistration, String>;

/// One settlement item of the snapshot, in `settlement_items` order.
struct Indexed {
    channel: u64,
    digest: u64,
    abandoned: bool,
    open: bool,
    stored: bool,
    completed: bool,
}

#[derive(Default)]
pub(super) struct Views {
    /// Rebuilt after the snapshot changed.
    index: Option<Vec<Indexed>>,
    /// Per channel: the digest of its items and open barriers, and the revision it was given.
    channels: HashMap<u64, (u64, u64)>,
    /// The same for the open barriers alone, answered for a channel with no items.
    barriers: (u64, u64),
    /// Evidence and classification results per item digest.
    own: HashMap<u64, [Option<Derived>; 2]>,
    /// Another channel's validation of the item, per item digest.
    other: HashMap<u64, [Option<Result<(), String>>; 2]>,
}

pub(super) fn settlement_items(
    state: &Snapshot,
    include_abandoned: bool,
) -> impl Iterator<Item = Item<'_>> {
    let registrations = state
        .live
        .iter()
        .map(|b| (&b.registration, Some(&b.entry)))
        .chain(state.planned.iter().map(|r| (r, None)))
        .chain(
            state
                .passive
                .iter()
                .filter(move |p| include_abandoned || p.state != collision::ABANDONED)
                .filter_map(|p| p.registration.as_ref().map(|r| (r, p.entry.as_ref()))),
        );
    registrations.filter_map(|(registration, entry)| {
        registration
            .native_settlement
            .as_ref()
            .map(|s| (registration, entry, s))
    })
}

fn evidence_open(settlement: &native::Settlement) -> bool {
    settlement.outcome.is_none() && !settlement.cleanup_complete && !settlement.not_sent()
}

fn evidence_item((registration, entry, settlement): Item<'_>) -> Derived {
    settlement.validate(registration)?;
    let open = evidence_open(settlement);
    Ok(native::EvidenceRegistration {
        devices: Vec::new(),
        namespace: registration.namespace.clone(),
        candidate: open && !settlement.extra.contains_key("foreign_prompt_barrier"),
        not_sent: settlement.not_sent(),
        barrier: match open {
            true => settlement.known_barrier(&registration.namespace)?,
            false => None,
        },
        ticket: settlement.ticket.clone(),
        frame_hash: registration.frame.class_hash.clone(),
        exact_frame_hash: registration.frame.hash.clone(),
        receipts: entry
            .into_iter()
            .flat_map(|e| e.events.iter())
            .filter(|e| matches!(e.kind.as_str(), "user" | "command"))
            .filter_map(|e| e.row.clone())
            .collect(),
    })
}

pub(super) fn evidence_registrations(
    state: &Snapshot,
    classify: bool,
) -> Result<Vec<native::EvidenceRegistration>, String> {
    (settlement_items(state, false))
        .filter(|(_, _, s)| classify || evidence_open(s))
        .map(evidence_item)
        .collect()
}

/// The part of a stored barrier's validation that reads outside the snapshot: the ticket's source
/// file must still be the one named, as `Source::validate` checks it inside `evidence_item`.
fn source_still_named(settlement: &native::Settlement) -> Result<(), String> {
    let ticket = &settlement.ticket;
    let source = ticket.source.as_ref().ok_or("barrier source missing")?;
    source.validate(&ticket.key)
}

fn other_check((registration, _, settlement): Item<'_>, classify: bool) -> Result<(), String> {
    match classify {
        true => settlement.validate_for_other_channel(registration),
        false => settlement.validate(registration),
    }
}

fn indexed(settlement: &native::Settlement, abandoned: bool, digest: u64) -> Indexed {
    Indexed {
        channel: settlement.ticket.channel_id,
        digest,
        abandoned,
        open: evidence_open(settlement),
        stored: settlement.extra.contains_key("foreign_prompt_barrier"),
        completed: settlement.cleanup_complete && settlement.outcome.is_some(),
    }
}

fn encoded_digest(value: &impl Serialize) -> Result<u64, String> {
    Ok(digest(
        serde_json::to_string(value)
            .map_err(|e| e.to_string())?
            .as_bytes(),
    ))
}

/// The snapshot's settlement items; a passive item's digest is its kept encoding's.
fn index(state: &mut Snapshot) -> Result<Vec<Indexed>, String> {
    let mut items = Vec::new();
    for bound in &state.live {
        if let Some(s) = &bound.registration.native_settlement {
            items.push(indexed(s, false, encoded_digest(bound)?));
        }
    }
    for registration in &state.planned {
        if let Some(s) = &registration.native_settlement {
            items.push(indexed(s, false, encoded_digest(registration)?));
        }
    }
    for passive in &mut state.passive {
        let settlement = (passive.registration.as_ref()).and_then(|r| r.native_settlement.as_ref());
        let Some(item) = settlement.map(|s| indexed(s, passive.state == collision::ABANDONED, 0))
        else {
            continue;
        };
        let digest = passive.encoding()?.1;
        items.push(Indexed { digest, ..item });
    }
    Ok(items)
}

fn digest_of(digests: impl Iterator<Item = u64>) -> u64 {
    let bytes: Vec<u8> = digests.flat_map(u64::to_le_bytes).collect();
    digest(&bytes)
}

impl Views {
    /// The snapshot is about to change; kept results stay keyed by item content.
    pub(super) fn invalidate(&mut self) {
        self.index = None;
    }

    /// Bytes read from disk: every result is derived again, revisions follow content.
    pub(super) fn forget(&mut self) {
        self.index = None;
        self.own.clear();
        self.other.clear();
    }

    fn ensure(&mut self, state: &mut Snapshot) -> Result<(), String> {
        if self.index.is_some() {
            return Ok(());
        }
        let index = index(state)?;
        let present: HashSet<u64> = index.iter().map(|i| i.digest).collect();
        self.own.retain(|digest, _| present.contains(digest));
        self.other.retain(|digest, _| present.contains(digest));
        let barrier = |i: &&Indexed| !i.abandoned && i.stored && !i.completed;
        let barriers = digest_of(index.iter().filter(barrier).map(|i| i.digest));
        if self.barriers.1 == 0 || self.barriers.0 != barriers {
            self.barriers = (barriers, super::read_stamp::next_revision());
        }
        let mut members = HashMap::<u64, Vec<u64>>::new();
        for item in &index {
            members.entry(item.channel).or_default().push(item.digest);
        }
        let old = std::mem::take(&mut self.channels);
        for (channel, digests) in members {
            let digest = digest_of(std::iter::once(barriers).chain(digests));
            let revision = (old.get(&channel))
                .filter(|(kept, _)| *kept == digest)
                .map_or_else(super::read_stamp::next_revision, |(_, revision)| *revision);
            self.channels.insert(channel, (digest, revision));
        }
        self.index = Some(index);
        Ok(())
    }

    pub(super) fn revision(&mut self, state: &mut Snapshot, channel: u64) -> Result<u64, String> {
        self.ensure(state)?;
        Ok((self.channels.get(&channel)).map_or(self.barriers.1, |(_, revision)| *revision))
    }

    /// `evidence_registrations`, keeping each result its item's content decides; a held stored
    /// barrier rechecks only its source file. Other channels' completed barriers need only stored
    /// data.
    pub(super) fn evidence(
        &mut self,
        state: &mut Snapshot,
        classify: bool,
        channel: Option<u64>,
        derived: &mut usize,
    ) -> Result<Vec<native::EvidenceRegistration>, String> {
        self.ensure(state)?;
        let Self {
            index, own, other, ..
        } = self;
        let index = index.as_deref().ok_or("channel index missing")?;
        let mode = usize::from(classify);
        let mut registrations = Vec::new();
        for (item, at) in settlement_items(state, true).zip(index) {
            if at.abandoned || !(classify || at.open) {
                continue;
            }
            if channel.is_some_and(|channel| channel != at.channel) {
                match own.get(&at.digest).and_then(|known| known[mode].as_ref()) {
                    Some(known) if !at.stored => {
                        known.as_ref().map_err(Clone::clone)?;
                    }
                    Some(Ok(_)) if classify && at.completed => {}
                    Some(Ok(_)) => source_still_named(item.2)?,
                    _ if at.stored => other_check(item, classify)?,
                    _ => other.entry(at.digest).or_default()[mode]
                        .get_or_insert_with(|| other_check(item, classify))
                        .clone()?,
                }
                continue;
            }
            let slot = &mut own.entry(at.digest).or_default()[mode];
            let result = match &*slot {
                Some(known) if !at.stored => known.clone(),
                Some(Ok(known)) => source_still_named(item.2).map(|()| known.clone()),
                _ => {
                    *derived += 1;
                    let fresh = evidence_item(item);
                    if !at.stored || fresh.is_ok() {
                        *slot = Some(fresh.clone());
                    }
                    fresh
                }
            };
            registrations.push(result?);
        }
        Ok(registrations)
    }
}
