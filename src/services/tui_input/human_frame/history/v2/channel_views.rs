//! Evidence results are kept per item and revisions per channel, so one channel's write leaves the
//! others' results and revisions; open stored barriers count in every channel's revision.
use super::*;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub(super) type Item<'a> = (&'a Registration, Option<&'a Entry>, &'a native::Settlement);
type Derived = Result<native::Shared, String>;

/// One settlement item of the snapshot, in `settlement_items` order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Slot {
    Live(usize),
    Planned(usize),
    Passive(usize),
}

impl Slot {
    fn item(self, state: &Snapshot) -> Option<Item<'_>> {
        let (registration, entry) = match self {
            Self::Live(at) => (&state.live[at].registration, Some(&state.live[at].entry)),
            Self::Planned(at) => (&state.planned[at], None),
            Self::Passive(at) => {
                let passive = &state.passive[at];
                (passive.registration.as_ref()?, passive.entry.as_ref())
            }
        };
        Some((
            registration,
            entry,
            registration.native_settlement.as_ref()?,
        ))
    }
}

struct Indexed {
    channel: u64,
    digest: u64,
    abandoned: bool,
    open: bool,
    stored: bool,
    completed: bool,
}

#[derive(Default)]
struct Index {
    items: BTreeMap<Slot, Indexed>,
    channels: HashMap<u64, BTreeSet<Slot>>,
    dynamic: BTreeSet<Slot>,
    stored: BTreeSet<(u64, Slot)>,
    foreign_errors: BTreeMap<Slot, String>,
}

#[derive(Debug, Default)]
pub(super) struct IndexCounts {
    pub(super) writer: u64,
    pub(super) rebuilds: usize,
    pub(super) digest_inputs: usize,
    pub(super) visits: usize,
    pub(super) reencoded: usize,
}

#[derive(Default)]
pub(super) struct IndexWork;

impl IndexWork {
    fn record(&mut self, record: impl FnOnce(&mut IndexCounts)) {
        observe_work(|work| {
            if let Some(index) = &mut work.index {
                record(index);
            }
        });
    }

    pub(super) fn visit(&mut self, channel: u64, reencoded: impl FnOnce() -> bool) {
        self.record(|work| {
            if channel != work.writer {
                work.visits += 1;
                work.reencoded += usize::from(reencoded());
            }
        });
    }

    pub(super) fn rebuild(&mut self) {
        self.record(|work| work.rebuilds += 1);
    }

    pub(super) fn channel_digest(&mut self, channel: u64, count: usize) {
        self.record(|work| {
            if channel != work.writer {
                work.digest_inputs += count;
            }
        });
    }
}

#[derive(Default)]
pub(super) struct Views {
    pub(super) work: IndexWork,
    index: Option<Index>,
    channels: HashMap<u64, (u64, u64)>,
    /// The same for the open barriers alone, answered for a channel with no items.
    barriers: (u64, u64),
    /// Evidence and classification results per item digest.
    own: HashMap<u64, [Option<Derived>; 2]>,
    /// Another channel's validation of the item, per item digest.
    other: HashMap<u64, Result<(), String>>,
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
    settlement.outcome.is_none()
        && !settlement.cleanup_complete
        && !settlement.not_sent()
        && !settlement.closed_episode_acked()
}

pub(super) fn evidence_item((registration, entry, settlement): Item<'_>, settled: bool) -> Derived {
    settlement.validate_history(registration, settled)?;
    let open = evidence_open(settlement);
    Ok(Arc::new(native::EvidenceRegistration {
        devices: Vec::new(),
        namespace: registration.namespace.clone(),
        candidate: open
            && !settlement.extra.contains_key("foreign_prompt_barrier")
            && settlement.closed_episode_proof().is_none(),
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
    }))
}

fn source_still_named(settlement: &native::Settlement) -> Result<(), String> {
    let ticket = &settlement.ticket;
    let source = ticket.source.as_ref().ok_or("barrier source missing")?;
    source.validate(&ticket.key)
}

impl Slot {
    fn changes(state: &mut Snapshot) -> Option<Vec<Self>> {
        let live = state.live.take_changes();
        let planned = state.planned.take_changes();
        let passive = state.passive.take_changes();
        Some(
            live?
                .into_iter()
                .map(Self::Live)
                .chain(planned?.into_iter().map(Self::Planned))
                .chain(passive?.into_iter().map(Self::Passive))
                .collect(),
        )
    }

    fn indexed(
        self,
        state: &mut Snapshot,
        work: &mut IndexWork,
    ) -> Result<Option<Indexed>, String> {
        let Some((_, _, settlement)) = self.item(state) else {
            return Ok(None);
        };
        let mut item = Indexed {
            channel: settlement.ticket.channel_id,
            digest: 0,
            abandoned: matches!(self, Self::Passive(at) if state.passive[at].state == collision::ABANDONED),
            open: evidence_open(settlement),
            stored: settlement.extra.contains_key("foreign_prompt_barrier"),
            completed: settlement.cleanup_complete && settlement.outcome.is_some(),
        };
        work.visit(
            item.channel,
            || !matches!(self, Self::Passive(at) if state.passive[at].digest.is_some()),
        );
        item.digest = match self {
            Self::Live(at) => encoded_digest(&state.live[at])?,
            Self::Planned(at) => encoded_digest(&state.planned[at])?,
            Self::Passive(at) => state.passive.digest_at(at)?,
        };
        Ok(Some(item))
    }
}

impl Index {
    fn members(&self, channel: Option<u64>) -> impl Iterator<Item = (&Slot, &Indexed)> {
        let selected = channel.and_then(|c| self.channels.get(&c));
        let all = channel.is_none().then(|| self.items.iter());
        selected
            .into_iter()
            .flatten()
            .map(|slot| (slot, &self.items[slot]))
            .chain(all.into_iter().flatten())
    }
}

fn digest_of(digests: impl Iterator<Item = u64>) -> u64 {
    let bytes: Vec<u8> = digests.flat_map(u64::to_le_bytes).collect();
    digest(&bytes)
}

impl Views {
    pub(super) fn is_indexed(&self) -> bool {
        self.index.is_some()
    }

    /// Entries and shallow byte estimates for the retained maps, results and index.
    pub(super) fn usage(&self) -> (usize, usize) {
        let mut entries = self.channels.len() + self.own.len() + self.other.len();
        let mut bytes = self.channels.len() * size_of::<(u64, (u64, u64))>()
            + self.own.len() * size_of::<(u64, [Option<Derived>; 2])>()
            + self.other.len() * size_of::<(u64, Result<(), String>)>();
        if let Some(index) = &self.index {
            entries += index.items.len() + index.stored.len();
            bytes += index.items.len() * size_of::<(Slot, Indexed)>()
                + index.channels.len() * size_of::<(u64, BTreeSet<Slot>)>()
                + (index.items.len() + index.dynamic.len()) * size_of::<Slot>()
                + index.foreign_errors.len() * size_of::<(Slot, String)>()
                + index.stored.len() * size_of::<(u64, Slot)>();
        }
        (entries, bytes)
    }

    pub(super) fn invalidate(&mut self) {
        self.index = None;
    }

    fn ensure(&mut self, state: &mut Snapshot) -> Result<(), String> {
        let changes = Slot::changes(state);
        if self.index.is_some() && changes.as_ref().is_some_and(Vec::is_empty) {
            return Ok(());
        }
        let full = self.index.is_none() || changes.is_none();
        let (mut index, slots) = match (self.index.take(), changes) {
            (Some(index), Some(slots)) => (index, slots),
            _ => {
                self.work.rebuild();
                let slots = (0..state.live.len())
                    .map(Slot::Live)
                    .chain((0..state.planned.len()).map(Slot::Planned))
                    .chain((0..state.passive.len()).map(Slot::Passive))
                    .collect();
                (Index::default(), slots)
            }
        };
        self.refresh(state, &mut index, slots, full)?;
        self.index = Some(index);
        Ok(())
    }

    fn refresh(
        &mut self,
        state: &mut Snapshot,
        index: &mut Index,
        slots: Vec<Slot>,
        full: bool,
    ) -> Result<(), String> {
        let mut touched = HashSet::new();
        let mut barriers_changed = full;
        for slot in slots {
            let next = slot.indexed(state, &mut self.work)?;
            if let Some(old) = index.items.get(&slot) {
                if next.as_ref().is_some_and(|i| i.digest == old.digest) {
                    continue;
                }
                touched.insert(old.channel);
                self.own.remove(&old.digest);
                self.other.remove(&old.digest);
                if let Some(members) = index.channels.get_mut(&old.channel) {
                    members.remove(&slot);
                }
                barriers_changed |= index.dynamic.remove(&slot);
                index.foreign_errors.remove(&slot);
                index.stored.remove(&(old.channel, slot));
                index.items.remove(&slot);
            }
            let Some(item) = next else { continue };
            touched.insert(item.channel);
            index.channels.entry(item.channel).or_default().insert(slot);
            if !item.abandoned {
                if item.stored {
                    index.stored.insert((item.channel, slot));
                }
                if item.stored && !item.completed {
                    barriers_changed |= index.dynamic.insert(slot);
                } else {
                    let (registration, _, settlement) =
                        slot.item(state).ok_or("indexed settlement missing")?;
                    let result = self.other.entry(item.digest).or_insert_with(|| {
                        settlement.validate_history(registration, item.completed)
                    });
                    if let Err(error) = result {
                        index.foreign_errors.insert(slot, error.clone());
                    }
                }
            }
            index.items.insert(slot, item);
        }
        if full {
            let present: HashSet<_> = index.items.values().map(|i| i.digest).collect();
            self.own.retain(|digest, _| present.contains(digest));
            self.other.retain(|digest, _| present.contains(digest));
            self.channels.retain(|c, _| index.channels.contains_key(c));
        }
        if barriers_changed {
            let barriers = digest_of(index.dynamic.iter().map(|slot| index.items[slot].digest));
            if self.barriers.1 == 0 || self.barriers.0 != barriers {
                self.barriers = (barriers, super::read_stamp::next_revision());
                for (_, revision) in self.channels.values_mut() {
                    *revision = super::read_stamp::next_revision();
                }
            }
        }
        for channel in touched {
            let members = &index.channels[&channel];
            if members.is_empty() {
                self.channels.remove(&channel);
                index.channels.remove(&channel);
                continue;
            }
            self.work.channel_digest(channel, members.len());
            let digest = digest_of(members.iter().map(|slot| index.items[slot].digest));
            let kept = self.channels.entry(channel).or_default();
            if kept.1 == 0 || kept.0 != digest {
                *kept = (digest, super::read_stamp::next_revision());
            }
        }
        Ok(())
    }

    pub(super) fn revision(&mut self, state: &mut Snapshot, channel: u64) -> Result<u64, String> {
        self.ensure(state)?;
        Ok((self.channels.get(&channel)).map_or(self.barriers.1, |(_, revision)| *revision))
    }

    pub(super) fn quiet_revision(
        &mut self,
        state: &mut Snapshot,
        channel: u64,
    ) -> Result<Option<u64>, String> {
        let revision = self.revision(state, channel)?;
        let index = self.index.as_ref().ok_or("channel index missing")?;
        if revision == 0 || !index.foreign_errors.is_empty() {
            return Ok(None);
        }
        for slot in &index.dynamic {
            if index.items[slot].channel != channel {
                let (registration, _, settlement) =
                    slot.item(state).ok_or("indexed settlement missing")?;
                settlement.validate(registration)?;
            }
        }
        for &(_, slot) in index
            .stored
            .range((channel, Slot::Live(0))..=(channel, Slot::Passive(usize::MAX)))
        {
            let at = &index.items[&slot];
            let settled = at.completed
                && matches!(slot, Slot::Passive(i) if state.passive[i].state == "settled");
            if !settled {
                let (_, _, settlement) = slot.item(state).ok_or("indexed settlement missing")?;
                source_still_named(settlement)?;
            }
        }
        Ok(Some(revision))
    }

    pub(super) fn has_open_barrier(
        &mut self,
        state: &mut Snapshot,
        channel: u64,
    ) -> Result<bool, String> {
        self.ensure(state)?;
        let index = self.index.as_ref().ok_or("channel index missing")?;
        Ok(index.members(Some(channel)).any(|(slot, item)| {
            slot.item(state).is_some_and(|(_, _, s)| {
                s.outcome.is_none()
                    && !s.closed_episode_acked()
                    && (item.stored || s.closed_episode_proof().is_some())
            })
        }))
    }

    pub(super) fn evidence(
        &mut self,
        state: &mut Snapshot,
        classify: bool,
        channel: Option<u64>,
        mut on_derived: impl FnMut(),
    ) -> Result<Vec<native::Shared>, String> {
        self.ensure(state)?;
        let index = self.index.as_ref().ok_or("channel index missing")?;
        let mode = usize::from(classify);
        if let Some(channel) = channel {
            for (slot, error) in &index.foreign_errors {
                let item = &index.items[slot];
                if item.channel != channel && (classify || item.open) {
                    return Err(error.clone());
                }
            }
            // Open stored barriers can affect another channel and depend on files outside
            // the ledger. Recheck only those, even when the ledger index is still current.
            for slot in &index.dynamic {
                let at = &index.items[slot];
                if at.channel != channel && (classify || at.open) {
                    let (registration, _, settlement) =
                        slot.item(state).ok_or("indexed settlement missing")?;
                    settlement.validate(registration)?;
                }
            }
        }
        let mut registrations = Vec::new();
        for (slot, at) in index.members(channel) {
            if at.abandoned || !(classify || at.open) {
                continue;
            }
            let item = slot.item(state).ok_or("indexed settlement missing")?;
            let settled = at.completed
                && matches!(slot, Slot::Passive(i) if state.passive[*i].state == "settled");
            let slot = &mut self.own.entry(at.digest).or_default()[mode];
            let result = match &*slot {
                Some(known) if !at.stored || settled => known.clone(),
                Some(Ok(known)) => source_still_named(item.2).map(|()| known.clone()),
                _ => {
                    on_derived();
                    let fresh = evidence_item(item, settled);
                    if !at.stored || fresh.is_ok() {
                        *slot = Some(fresh.clone());
                    }
                    fresh
                }
            };
            let result = result?;
            if !item.2.closed_episode_acked() {
                registrations.push(result);
            }
        }
        Ok(registrations)
    }
}
