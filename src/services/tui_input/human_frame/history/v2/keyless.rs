use super::*;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::time::SystemTime;

const AMBIGUOUS: &str = "ambiguous ledger identity";
const KEYED: &str = "a non-scoped writer changes no keyed entry";

pub(in super::super) fn update<T>(
    path: &Path,
    apply: impl FnOnce(&mut Store) -> Result<T, String>,
) -> Result<T, String> {
    Registry::shared(path.to_path_buf()).locked(true, |_| Ok(()), |state| reconcile(state, apply))
}

pub(in super::super) fn register(path: &Path, next: Entry) -> Result<(), String> {
    Registry::shared(path.to_path_buf()).locked(
        true,
        |_| Ok(()),
        |state| {
            let mut identities = HashSet::new();
            let (mut duplicate, mut unconfirmed) = (false, false);
            for (candidate, _) in candidates(state) {
                let identity = match candidate {
                    OwnedEntry::Bound(entry) => {
                        if entry.path == next.path {
                            duplicate |= entry.id == next.id;
                            unconfirmed |= entry.provider == next.provider
                                && entry.session == next.session
                                && entry.hash == next.hash
                                && entry.file == next.file
                                && append::unbound(entry);
                        }
                        (entry.id.as_str(), entry.path.as_path())
                    }
                    OwnedEntry::Unbound(registration) => (
                        registration.key["attempt"]["nonce"]
                            .as_str()
                            .unwrap_or_default(),
                        Path::new(""),
                    ),
                };
                if !identities.insert(identity) {
                    return Err(AMBIGUOUS.into());
                }
            }
            if duplicate {
                return Err("frame attempt already registered".into());
            }
            if identities.len() >= CAPACITY {
                return Err("frame ledger full".into());
            }
            if unconfirmed {
                return Err("identical frame still unconfirmed".into());
            }
            state.passive.push(keyless(next, None));
            Ok(())
        },
    )
}

/// Applies `apply`'s change of the owned view to keyless slots, matched by (id, path); a keyed
/// change, a repeated identity or a first native event a keyed registration may own refuses all.
fn reconcile<T>(
    state: &mut Snapshot,
    apply: impl FnOnce(&mut Store) -> Result<T, String>,
) -> Result<T, String> {
    let mut before = HashMap::new();
    let mut store = Store::default();
    for (candidate, slot) in candidates(state) {
        let entry = match candidate {
            OwnedEntry::Bound(entry) => Cow::Borrowed(entry),
            OwnedEntry::Unbound(_) => Cow::Owned(materialize(candidate, || {})),
        };
        let identity = (entry.id.clone(), entry.path.clone());
        let events = entry.events.len();
        store.entries.push(entry.as_ref().clone());
        if before.insert(identity, (entry, slot, events)).is_some() {
            return Err(AMBIGUOUS.into());
        }
    }
    let result = apply(&mut store)?;
    let (mut changed, mut added, mut seen) = (Vec::new(), Vec::new(), HashSet::new());
    for entry in store.entries {
        let identity = (entry.id.clone(), entry.path.clone());
        if !seen.insert(identity.clone()) {
            return Err(AMBIGUOUS.into());
        }
        let Some((old, slot, events)) = before.remove(&identity) else {
            added.push(entry);
            continue;
        };
        if entry.ne(old.as_ref()) {
            changed.push((slot.ok_or(KEYED)?, events, entry));
        }
    }
    let mut removed = (before.into_values())
        .map(|(_, slot, _)| slot.ok_or(KEYED))
        .collect::<Result<Vec<_>, _>>()?;
    let new_events = (changed.iter().map(|(_, events, entry)| (*events, entry)))
        .chain(added.iter().map(|entry| (0, entry)));
    for (events, entry) in new_events {
        let start = (entry.append.as_ref())
            .and_then(append::State::receipt_start)
            .unwrap_or(u64::MAX);
        if (entry.events.iter().skip(events))
            .any(|event| collision::contests_migrated(state, entry, &event.kind, start))
        {
            return Err("a same-frame V2 registration may own this native row".into());
        }
    }
    for (at, _, entry) in changed {
        let mut slot = state.passive.item_mut(at);
        *slot = keyless(entry, slot.registered_at);
    }
    removed.sort_unstable_by(|a, b| b.cmp(a));
    for at in removed {
        state.passive.remove(at);
    }
    state
        .passive
        .extend(added.into_iter().map(|entry| keyless(entry, None)));
    Ok(result)
}

/// The passive shape migration gives the same V1 entry.
fn keyless(entry: Entry, registered_at: Option<NonZeroU64>) -> Digested<Passive> {
    let retained = entry.events.is_empty();
    let registered_at = if retained {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .ok()
            .and_then(|age| NonZeroU64::new(age.as_secs()))
            .or(registered_at)
    } else {
        registered_at
    };
    Digested {
        value: Passive {
            registration: None,
            state: if retained { "retained" } else { "settled" }.into(),
            entry: Some(entry),
            retired_at: None,
        },
        #[cfg(unix)]
        digest: None,
        registered_at,
    }
}

#[cfg(test)]
#[path = "keyless_platform_tests.rs"]
mod platform_tests;
#[cfg(all(test, unix))]
#[path = "keyless_tests.rs"]
mod tests;
