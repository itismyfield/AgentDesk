use std::collections::{HashMap, hash_map::Entry};

use crate::services::tui_o::store::rotation::Rotation;
use crate::services::tui_o::store::spool::{Cursor, source_key};

#[derive(Default)]
pub(super) struct OrderWork {
    #[cfg(any(test, feature = "test-support"))]
    pub(super) links_checked: usize,
}

impl OrderWork {
    fn check_link(&mut self) {
        #[cfg(any(test, feature = "test-support"))]
        {
            self.links_checked += 1;
        }
    }
}

pub(super) fn sort(rotation: &Rotation, cursors: &mut [Cursor]) -> OrderWork {
    let mut work = OrderWork::default();
    if cursors.len() < 2 {
        return work;
    }

    let hop_limit = rotation.successors.len();
    let mut previous = HashMap::with_capacity(hop_limit);
    for (old, next) in &rotation.successors {
        work.check_link();
        // Keep the first old key in the ledger's BTreeMap order.
        previous
            .entry(source_key(&next.source))
            .or_insert(old.as_str());
    }

    let mut depths = HashMap::with_capacity(previous.len());
    let mut path = Vec::new();
    for key in previous.keys() {
        let mut key = key.as_str();
        let mut depth = loop {
            let slot = match depths.entry(key) {
                Entry::Occupied(slot) => break *slot.get(),
                Entry::Vacant(slot) => slot,
            };
            let Some(&old) = previous.get(key) else {
                slot.insert(0);
                break 0;
            };
            work.check_link();
            // A revisit on this walk hits the same hop limit as the old cyclic walk.
            slot.insert(hop_limit);
            path.push(key);
            key = old;
        };
        for key in path.drain(..).rev() {
            depth = (depth + 1).min(hop_limit);
            depths.insert(key, depth);
        }
    }

    cursors.sort_by_cached_key(|cursor| {
        let key = source_key(&cursor.source);
        let depth = depths.get(key.as_str()).copied().unwrap_or(0);
        let seq = rotation.links.get(&key).map_or(0, |link| link.seq);
        (depth, seq)
    });
    work
}
