//! Membership confirms delivery only; terminal evidence still needs its separate result CAS.
use super::*;
use collision::Candidate;
use std::borrow::Cow;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

pub struct ReceiptDecision(PathBuf, Reason);
pub type ReceiptProbe<'a> = (&'a ReceiptDecision, Subject<'a>, Row<'a>, &'a [u64]);
type Subject<'a> = (&'a str, &'a Ticket);
type Row<'a> = (&'a str, &'a str, (u64, u64), &'a str);

enum Reason {
    Mismatch(&'static str),
    Occupied(Blocker, Event),
    Contested(Blocker),
    Recorded,
}

enum Blocker {
    Registered(String, Value),
    Passive(AtomicUsize, String, PathBuf, [u64; 2]),
}

impl Blocker {
    fn of((owner, entry, _, at): Candidate<'_>) -> Option<Self> {
        match owner {
            Some(r) => Some(Self::Registered(r.namespace.clone(), r.key.clone())),
            None => entry
                .map(|e| Self::Passive(AtomicUsize::new(at), e.id.clone(), e.path.clone(), e.file)),
        }
    }

    fn still(&self, state: &Snapshot, check: impl Fn(Candidate<'_>) -> bool) -> bool {
        match self {
            Self::Registered(ns, key) => state
                .live
                .positions(ns, key)
                .map(|at| {
                    let b = &state.live[at];
                    (Some(&b.registration), Some(&b.entry), "live", 0)
                })
                .chain(
                    state
                        .planned
                        .positions(ns, key)
                        .map(|at| (Some(&state.planned[at]), None, "planned", 0)),
                )
                .chain(
                    state
                        .passive
                        .positions(ns, key)
                        .map(|at| collision::passive(at, &state.passive[at])),
                )
                .any(check),
            Self::Passive(hint, id, path, file) => {
                let identify = |at: usize| {
                    let p = state.passive.get(at)?;
                    let e = p.entry.as_ref()?;
                    (p.registration.is_none() && e.id == *id && e.path == *path && e.file == *file)
                        .then(|| collision::passive(at, p))
                };
                if let Some(candidate) = identify(hint.load(Relaxed)) {
                    return check(candidate);
                }
                (0..state.passive.len())
                    .find_map(identify)
                    .is_some_and(|candidate| {
                        hint.store(candidate.3, Relaxed);
                        check(candidate)
                    })
            }
        }
    }
}

const IDENTITY: &str = "native receipt identity/hash/key mismatch";
const ENTRY: &str = "native receipt entry changed";

fn candidate<'a>(
    state: &'a Snapshot,
    (namespace, ticket): Subject<'_>,
    hash: &str,
) -> Result<(&'a Registration, &'a Entry), Cow<'static, str>> {
    let source = ticket
        .source
        .as_ref()
        .ok_or("native receipt source missing")?;
    let (r, entry) = state
        .locate(namespace, &ticket.key)
        .ok_or("native registration missing")?;
    let current = r
        .native_settlement
        .as_ref()
        .ok_or("native ticket missing")?;
    current.validate(r).map_err(Cow::Owned)?;
    if current.ticket != *ticket
        || current.closed_episode_proof().is_some()
        || r.source.as_ref() != Some(source)
        || current.extra.get("any_key") != Some(&Value::Bool(true))
        || r.frame.hash != hash
        || state.abandoned(namespace, &ticket.key)
    {
        return Err(IDENTITY.into());
    }
    let entry = entry.ok_or("native receipt entry missing")?;
    if entry.hash != hash
        || entry.path != source.transcript
        || entry.file != source.file
        || entry.offset != source.offset
    {
        return Err(ENTRY.into());
    }
    Ok((r, entry))
}

fn occupancy<'a>(
    (_, other, _, _): Candidate<'a>,
    entry: &Entry,
    devices: &[u64],
    target: (&str, &str),
) -> Option<&'a Event> {
    let other = other?;
    (other.path == entry.path && same_registered_file(other.file, entry.file, devices))
        .then(|| {
            other
                .events
                .iter()
                .find(|event| event.key.split_once(':') == Some(target))
        })
        .flatten()
}

fn own_event(
    (owner, entry, _, _): Candidate<'_>,
    (namespace, ticket): Subject<'_>,
    target: (&str, &str),
) -> bool {
    owner.is_some_and(|r| r.namespace == namespace && r.key == ticket.key)
        && entry.is_some_and(|e| exact_event(e, target))
}

fn exact_event(entry: &Entry, target: (&str, &str)) -> bool {
    entry.events.iter().any(|v| {
        v.key.split_once(':') == Some(target)
            && v.kind == target.0
            && v.row.as_deref() == Some(target.1)
    })
}

impl ReceiptDecision {
    pub const CONTESTED: &'static str = "native receipt ownership unresolved";

    pub fn is_contested(&self) -> bool {
        matches!(self.1, Reason::Contested(_))
    }

    fn still(&self, state: &Snapshot, subject: Subject<'_>, row: Row<'_>, devices: &[u64]) -> bool {
        let (kind, id, range, hash) = row;
        let current = candidate(state, subject, hash);
        let target = (kind, id);
        match (&self.1, current) {
            (Reason::Mismatch(reason), Err(Cow::Borrowed(current))) => *reason == current,
            (Reason::Contested(blocker), Ok(own)) => blocker.still(state, |other| {
                collision::challenges(other, own, (kind, range.0))
            }),
            (Reason::Occupied(blocker, event), Ok((_, entry))) => blocker.still(state, |other| {
                occupancy(other, entry, devices, target)
                    .is_some_and(|e| e.kind == event.kind && e.row == event.row)
                    && !own_event(other, subject, target)
            }),
            (Reason::Recorded, Ok((_, entry))) => exact_event(entry, target),
            _ => false,
        }
    }
}

pub struct ChannelClassification {
    pub revision: u64,
    pub receipts_checked: Vec<bool>,
    pub has_open_barrier: bool,
    pub registrations: Vec<Shared>,
}

impl Registry {
    #[track_caller]
    pub fn native_classification_for_channel(
        &self,
        channel: u64,
    ) -> Result<ChannelClassification, String> {
        self.native_classification_with_receipts(channel, std::iter::empty())
    }

    #[track_caller]
    pub fn native_classification_with_receipts<'a>(
        &self,
        channel: u64,
        probes: impl Iterator<Item = ReceiptProbe<'a>>,
    ) -> Result<ChannelClassification, String> {
        self.inspect_cache(|cache| {
            Ok(ChannelClassification {
                revision: cache.channel_revision(channel)?,
                receipts_checked: probes
                    .map(|(proof, subject, row, devices)| {
                        proof.0 == self.path
                            && subject.1.channel_id == channel
                            && cache
                                .state()
                                .is_some_and(|s| proof.still(s, subject, row, devices))
                    })
                    .collect(),
                has_open_barrier: cache.has_open_barrier(channel)?,
                registrations: cache.evidence(true, Some(channel))?,
            })
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn try_native_receipt(
        &self,
        namespace: &str,
        ticket: &Ticket,
        receipt: (&str, &str, (u64, u64), u64, &str),
        expected: &str,
    ) -> Result<(), String> {
        self.try_scoped_native_receipt(namespace, ticket, receipt, (expected, &[]), &mut None)
    }

    #[track_caller]
    pub fn try_scoped_native_receipt(
        &self,
        namespace: &str,
        ticket: &Ticket,
        (kind, row, range, through, observed_hash): (&str, &str, (u64, u64), u64, &str),
        (expected, devices): (&str, &[u64]),
        decision: &mut Option<ReceiptDecision>,
    ) -> Result<(), String> {
        *decision = None;
        let source = ticket
            .source
            .as_ref()
            .ok_or("native receipt source missing")?;
        source.validate(&ticket.key)?;
        if !matches!(kind, "user" | "command")
            || row.is_empty()
            || range.0 < source.offset
            || range.0 >= range.1
            || range.1 > through
        {
            return Err("native receipt range/kind mismatch".into());
        }
        let subject = (namespace, ticket);
        let target = (kind, row);
        let proof = |reason| ReceiptDecision(self.path.clone(), reason);
        let result = self.try_control_transaction_checked(
            ticket,
            |state| {
                let own = candidate(state, subject, observed_hash).map_err(|e| {
                    if let Cow::Borrowed(reason @ (IDENTITY | ENTRY)) = e {
                        *decision = Some(proof(Reason::Mismatch(reason)));
                    }
                    e.into_owned()
                })?;
                let entry = own.1;
                let registrations = scoped_registrations(state, ticket, devices)?;
                if registrations_fingerprint(&registrations)? != expected {
                    return Err("native receipt registrations superseded".into());
                }
                if let Some((other, event)) = collision::candidates(state).find_map(|other| {
                    occupancy(other, entry, devices, target).map(|event| (other, event))
                }) {
                    return if own_event(other, subject, target) {
                        Ok(None)
                    } else {
                        *decision =
                            Blocker::of(other).map(|b| proof(Reason::Occupied(b, event.clone())));
                        Err("native receipt row occupied".into())
                    };
                }
                if let Some(other) = collision::candidates(state)
                    .find(|other| collision::challenges(*other, own, (kind, range.0)))
                {
                    *decision = Blocker::of(other).map(|b| proof(Reason::Contested(b)));
                    return Err(ReceiptDecision::CONTESTED.into());
                }
                Ok(Some(Event {
                    key: format!("{kind}:{row}"),
                    row: Some(row.into()),
                    kind: kind.into(),
                }))
            },
            |state, event| {
                let Some(event) = event else { return Ok(()) };
                if let Some(at) = state.live.find(namespace, &ticket.key) {
                    state.live.item_mut(at).entry.events.push(event);
                } else if let Some(at) = state.passive.find(namespace, &ticket.key) {
                    (state.passive.item_mut(at))
                        .entry
                        .as_mut()
                        .ok_or("native receipt passive entry missing")?
                        .events
                        .push(event);
                } else {
                    return Err("native receipt bound entry missing".into());
                }
                state.version = 3;
                Ok(())
            },
        );
        if result.is_ok() {
            *decision = Some(proof(Reason::Recorded));
        }
        result
    }
}
