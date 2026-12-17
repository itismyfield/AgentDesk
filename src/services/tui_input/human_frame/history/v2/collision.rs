//! Native collision candidates, kept apart from live slot accounting: returning a slot after a
//! local submit never releases a candidate; only a native event or an exact abandon does.
use super::*;

/// Passive state of a registration the queue proved was never sent; it can own no native row.
pub(super) const ABANDONED: &str = "abandoned";

/// Whether another registration could still own the native row `entry` is being matched to.
pub(super) fn contested(
    state: &Snapshot,
    (_, _, registration, entry): (&str, &Value, &Registration, &Entry),
    kind: &str,
    offset: u64,
) -> bool {
    candidates(state).any(|other| challenges(other, (registration, entry), (kind, offset)))
}

/// Whether a V2 registration could still own the row a keyless `entry` binds; other keyless
/// entries are left to the V1 rules.
pub(super) fn contests_migrated(state: &Snapshot, entry: &Entry, kind: &str, offset: u64) -> bool {
    candidates(state)
        .filter(|other| other.0.is_some())
        .any(|other| {
            rival(
                other,
                |r| {
                    r.frame.hash == entry.hash
                        && r.key["attempt"]["provider"] == entry.provider.as_str()
                        && r.key["attempt"]["target"]["owner"] == entry.session.as_str()
                },
                (entry, kind, offset),
            )
        })
}

pub(super) fn challenges(
    other: Candidate<'_>,
    (registration, entry): (&Registration, &Entry),
    window: (&str, u64),
) -> bool {
    !other
        .0
        .is_some_and(|r| r.namespace == registration.namespace && r.key == registration.key)
        && rival(
            other,
            |r| {
                r.frame.hash == registration.frame.hash
                    && r.key["attempt"]["target"] == registration.key["attempt"]["target"]
            },
            (entry, window.0, window.1),
        )
}

pub(super) type Candidate<'a> = (Option<&'a Registration>, Option<&'a Entry>, &'a str, usize);

pub(super) fn passive(at: usize, p: &Passive) -> Candidate<'_> {
    (
        p.registration.as_ref(),
        p.entry.as_ref(),
        p.state.as_str(),
        at,
    )
}

pub(super) fn candidates(state: &Snapshot) -> impl Iterator<Item = Candidate<'_>> {
    let live = state
        .live
        .iter()
        .map(|b| (Some(&b.registration), Some(&b.entry), "live", 0));
    let planned = state.planned.iter().map(|r| (Some(r), None, "planned", 0));
    live.chain(planned).chain(
        state
            .passive
            .iter()
            .enumerate()
            .map(|(at, p)| passive(at, p)),
    )
}

fn rival(
    (owner, other, status, _): Candidate<'_>,
    planned_rival: impl FnOnce(&Registration) -> bool,
    (entry, kind, offset): (&Entry, &str, u64),
) -> bool {
    if status == ABANDONED
        || owner.is_some_and(|r| {
            r.native_settlement
                .as_ref()
                .is_some_and(|s| s.not_sent() || s.closed_episode_acked())
        })
    {
        return false;
    }
    let Some(other) = other else {
        return owner.is_some_and(planned_rival);
    };
    let unconfirmed = status != "settled" || owner.is_some();
    let native = other
        .events
        .iter()
        .any(|event| matches!(event.kind.as_str(), "codex" | "user" | "command"));
    other.path == entry.path
        && other.file == entry.file
        && other.hash == entry.hash
        && other.offset <= offset
        && ((unconfirmed && !native)
            || (matches!(kind, "command" | "user")
                && other.events.iter().any(|event| event.kind == "enqueue")))
}
