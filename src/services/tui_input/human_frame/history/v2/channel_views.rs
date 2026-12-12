//! Evidence results are kept per item and revisions per channel, so one channel's write leaves the
//! others' results and revisions; open stored barriers count in every channel's revision.
use super::*;
use std::collections::{HashMap, HashSet};

pub(super) type Item<'a> = (&'a Registration, Option<&'a Entry>, &'a native::Settlement);
type Derived = Result<native::Shared, String>;

/// One settlement item of the snapshot, in `settlement_items` order.
#[derive(Clone, Copy)]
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
    slot: Slot,
    channel: u64,
    digest: u64,
    abandoned: bool,
    open: bool,
    stored: bool,
    completed: bool,
}

#[derive(Default)]
struct Index {
    items: Vec<Indexed>,
    channels: HashMap<u64, Vec<usize>>,
    dynamic: Vec<usize>,
    foreign_errors: [Vec<(u64, String)>; 2],
}

#[derive(Default)]
pub(super) struct Views {
    #[cfg(test)]
    pub(super) work: super::read_stamp::tests::IndexWork,
    /// Rebuilt after the snapshot changed.
    index: Option<Index>,
    /// Per channel: the digest of its items and open barriers, and the revision it was given.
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
    settlement.outcome.is_none() && !settlement.cleanup_complete && !settlement.not_sent()
}

pub(super) fn evidence_item((registration, entry, settlement): Item<'_>) -> Derived {
    settlement.validate(registration)?;
    let open = evidence_open(settlement);
    Ok(Arc::new(native::EvidenceRegistration {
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
    }))
}

/// The part of a stored barrier's validation that reads outside the snapshot: the ticket's source
/// file must still be the one named, as `Source::validate` checks it inside `evidence_item`.
fn source_still_named(settlement: &native::Settlement) -> Result<(), String> {
    let ticket = &settlement.ticket;
    let source = ticket.source.as_ref().ok_or("barrier source missing")?;
    source.validate(&ticket.key)
}

fn indexed(slot: Slot, settlement: &native::Settlement, abandoned: bool, digest: u64) -> Indexed {
    Indexed {
        slot,
        channel: settlement.ticket.channel_id,
        digest,
        abandoned,
        open: evidence_open(settlement),
        stored: settlement.extra.contains_key("foreign_prompt_barrier"),
        completed: settlement.cleanup_complete && settlement.outcome.is_some(),
    }
}

/// The snapshot's settlement items, each with its encoding's digest.
fn index(
    state: &mut Snapshot,
    #[cfg(test)] work: &mut super::read_stamp::tests::IndexWork,
) -> Result<Vec<Indexed>, String> {
    #[cfg(test)]
    {
        work.rebuilds += 1;
    }
    let mut items = Vec::new();
    for (at, bound) in state.live.iter().enumerate() {
        if let Some(s) = &bound.registration.native_settlement {
            #[cfg(test)]
            work.visit(s.ticket.channel_id, true);
            items.push(indexed(Slot::Live(at), s, false, encoded_digest(bound)?));
        }
    }
    for (at, registration) in state.planned.iter().enumerate() {
        if let Some(s) = &registration.native_settlement {
            #[cfg(test)]
            work.visit(s.ticket.channel_id, true);
            items.push(indexed(
                Slot::Planned(at),
                s,
                false,
                encoded_digest(registration)?,
            ));
        }
    }
    for at in 0..state.passive.len() {
        let passive = &state.passive[at];
        let settlement = (passive.registration.as_ref()).and_then(|r| r.native_settlement.as_ref());
        let Some(item) = settlement.map(|s| {
            indexed(
                Slot::Passive(at),
                s,
                passive.state == collision::ABANDONED,
                0,
            )
        }) else {
            continue;
        };
        #[cfg(test)]
        work.visit(item.channel, passive.digest.is_none());
        let digest = state.passive.digest_at(at)?;
        items.push(Indexed { digest, ..item });
    }
    Ok(items)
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
            entries += index.items.len();
            bytes += size_of_val(index.items.as_slice())
                + index.channels.len() * size_of::<(u64, Vec<usize>)>()
                + (index.items.len() + index.dynamic.len()) * size_of::<usize>();
        }
        (entries, bytes)
    }

    /// The snapshot is about to change; kept results stay keyed by item content.
    pub(super) fn invalidate(&mut self) {
        self.index = None;
    }

    fn ensure(&mut self, state: &mut Snapshot) -> Result<(), String> {
        if self.index.is_some() {
            return Ok(());
        }
        let items = index(
            state,
            #[cfg(test)]
            &mut self.work,
        )?;
        let present: HashSet<u64> = items.iter().map(|i| i.digest).collect();
        self.own.retain(|digest, _| present.contains(digest));
        self.other.retain(|digest, _| present.contains(digest));
        let barrier = |i: &&Indexed| !i.abandoned && i.stored && !i.completed;
        let barriers = digest_of(items.iter().filter(barrier).map(|i| i.digest));
        if self.barriers.1 == 0 || self.barriers.0 != barriers {
            self.barriers = (barriers, super::read_stamp::next_revision());
        }
        let mut index = Index {
            items,
            ..Index::default()
        };
        for (at, item) in index.items.iter().enumerate() {
            index.channels.entry(item.channel).or_default().push(at);
            if item.abandoned {
                continue;
            }
            if item.stored && !item.completed {
                index.dynamic.push(at);
                continue;
            }
            let (registration, _, settlement) =
                item.slot.item(state).ok_or("indexed settlement missing")?;
            let result = self
                .other
                .entry(item.digest)
                .or_insert_with(|| settlement.validate_for_other_channel(registration));
            if let Err(error) = result {
                // At most two distinct channels are needed to report an error outside any
                // requested channel. The requested channel validates its own items.
                for mode in usize::from(!item.open)..=1 {
                    let errors = &mut index.foreign_errors[mode];
                    if errors.len() < 2
                        && !errors.iter().any(|(channel, _)| *channel == item.channel)
                    {
                        errors.push((item.channel, error.clone()));
                    }
                }
            }
        }
        let old = std::mem::take(&mut self.channels);
        for (&channel, members) in &index.channels {
            #[cfg(test)]
            if channel != self.work.writer {
                self.work.digest_inputs += members.len();
            }
            let digest = digest_of(
                std::iter::once(barriers).chain(members.iter().map(|&at| index.items[at].digest)),
            );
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

    pub(super) fn has_open_barrier(
        &mut self,
        state: &mut Snapshot,
        channel: u64,
    ) -> Result<bool, String> {
        self.ensure(state)?;
        let index = self.index.as_ref().ok_or("channel index missing")?;
        Ok(index
            .channels
            .get(&channel)
            .into_iter()
            .flatten()
            .any(|&at| {
                let item = &index.items[at];
                item.stored
                    && item
                        .slot
                        .item(state)
                        .is_some_and(|(_, _, settlement)| settlement.outcome.is_none())
            }))
    }

    /// Evidence registrations, keeping each result its item's content decides; a held stored
    /// barrier rechecks only its source file, another channel's completed one only stored data.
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
            if let Some((_, error)) = index.foreign_errors[mode]
                .iter()
                .find(|(owner, _)| *owner != channel)
            {
                return Err(error.clone());
            }
            // Open stored barriers can affect another channel and depend on files outside
            // the ledger. Recheck only those, even when the ledger index is still current.
            for at in index.dynamic.iter().map(|&at| &index.items[at]) {
                if at.channel != channel && (classify || at.open) {
                    let (registration, _, settlement) =
                        at.slot.item(state).ok_or("indexed settlement missing")?;
                    settlement.validate(registration)?;
                }
            }
        }
        let members =
            channel.map(|channel| index.channels.get(&channel).map_or(&[][..], Vec::as_slice));
        let mut registrations = Vec::new();
        let all = if channel.is_none() {
            0..index.items.len()
        } else {
            0..0
        };
        let selected = members.into_iter().flatten().copied().chain(all);
        for at in selected.map(|at| &index.items[at]) {
            if at.abandoned || !(classify || at.open) {
                continue;
            }
            let item = at.slot.item(state).ok_or("indexed settlement missing")?;
            let slot = &mut self.own.entry(at.digest).or_default()[mode];
            let result = match &*slot {
                Some(known) if !at.stored => known.clone(),
                Some(Ok(known)) => source_still_named(item.2).map(|()| known.clone()),
                _ => {
                    on_derived();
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
