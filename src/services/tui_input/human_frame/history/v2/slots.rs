use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::OnceLock;

pub(super) trait Keyed: Serialize {
    fn keyed(&self) -> Option<&Registration>;

    fn shard(&self) -> u8 {
        self.keyed().map_or(0, journal::registration_shard)
    }
}

impl Keyed for Bound {
    fn keyed(&self) -> Option<&Registration> {
        Some(&self.registration)
    }
}

impl Keyed for Registration {
    fn keyed(&self) -> Option<&Registration> {
        Some(self)
    }
}

impl Keyed for Digested<Passive> {
    fn keyed(&self) -> Option<&Registration> {
        self.registration.as_ref()
    }

    fn shard(&self) -> u8 {
        if let Some(registration) = &self.registration {
            return journal::registration_shard(registration);
        }
        self.entry.as_ref().map_or(0, journal::entry_shard)
    }
}

#[derive(Default)]
struct Indexes {
    keys: OnceLock<Vec<(u64, usize)>>,
    changed: Option<BTreeSet<usize>>,
}

#[derive(Clone, Copy)]
pub(super) struct Edit {
    pub id: u64,
    pub shard: u8,
}

enum Before {
    New,
    Existing(Option<blake3::Hash>),
}

pub(super) struct Slots<T> {
    items: Vec<T>,
    ids: Vec<Edit>,
    next: u64,
    sizes: [usize; journal::PARTITIONS],
    edits: BTreeMap<u64, (u8, Before)>,
    indexes: Box<Indexes>,
}

impl<T> Default for Slots<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            ids: Vec::new(),
            next: 0,
            sizes: [0; journal::PARTITIONS],
            edits: BTreeMap::new(),
            indexes: Box::default(),
        }
    }
}

impl<T: Keyed> From<Vec<T>> for Slots<T> {
    fn from(items: Vec<T>) -> Self {
        let mut slots = Self::default();
        for value in items {
            let shard = value.shard();
            slots.ids.push(Edit {
                id: slots.next,
                shard,
            });
            slots.next += 1;
            slots.sizes[usize::from(shard)] += 1;
            slots.items.push(value);
        }
        slots
    }
}

impl<T: Keyed> FromIterator<T> for Slots<T> {
    fn from_iter<I: IntoIterator<Item = T>>(items: I) -> Self {
        Vec::from_iter(items).into()
    }
}

impl<T> std::ops::Deref for Slots<T> {
    type Target = Vec<T>;
    fn deref(&self) -> &Vec<T> {
        &self.items
    }
}

impl<T: Serialize> Serialize for Slots<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.items.serialize(serializer)
    }
}

impl<'de, T: Keyed + Deserialize<'de>> Deserialize<'de> for Slots<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Vec::deserialize(deserializer).map(Self::from)
    }
}

impl<T: Keyed> Slots<T> {
    pub(super) fn from_records(next: u64, records: BTreeMap<u64, (u8, T)>) -> Self {
        let mut slots = Self {
            next,
            ..Self::default()
        };
        for (id, (shard, value)) in records {
            slots.ids.push(Edit { id, shard });
            slots.sizes[usize::from(shard)] += 1;
            slots.items.push(value);
        }
        slots
    }

    pub(super) fn next(&self) -> u64 {
        self.next
    }

    pub(super) fn set_next(&mut self, next: u64) {
        self.next = next;
    }

    pub(super) fn records(&self) -> impl Iterator<Item = (Edit, &T)> {
        self.ids.iter().copied().zip(&self.items)
    }

    pub(super) fn shard_len(&self, shard: u8) -> usize {
        self.sizes[usize::from(shard)]
    }

    pub(super) fn by_id(&self, id: u64) -> Option<&T> {
        self.position(id).ok().map(|at| &self.items[at])
    }

    fn position(&self, id: u64) -> Result<usize, usize> {
        self.ids.binary_search_by_key(&id, |edit| edit.id)
    }

    pub(super) fn edits(&mut self) -> Result<Vec<Edit>, String> {
        let dirty = std::mem::take(&mut self.edits);
        let mut edits = Vec::with_capacity(dirty.len());
        for (id, (shard, before)) in dirty {
            match (before, self.by_id(id)) {
                (Before::New, None) => continue,
                (Before::Existing(Some(old)), Some(item))
                    if journal::digest_value(item)? == old =>
                {
                    continue;
                }
                _ => edits.push(Edit { id, shard }),
            }
        }
        Ok(edits)
    }

    pub(super) fn apply(&mut self, edit: Edit, value: Option<T>) -> Result<(), String> {
        match (self.position(edit.id), value) {
            (Ok(at), Some(value)) if self.ids[at].shard == edit.shard => {
                let changed_key = item_hash(&self.items[at]) != item_hash(&value);
                self.mark(at);
                if changed_key {
                    self.indexes.keys.take();
                }
                self.items[at] = value;
            }
            (Ok(at), None) if self.ids[at].shard == edit.shard => {
                self.ids.remove(at);
                self.items.remove(at);
                self.sizes[usize::from(edit.shard)] -= 1;
                *self.indexes = Indexes::default();
            }
            (Err(at), Some(value)) => {
                if at == self.items.len() {
                    self.push_at(edit, value);
                } else {
                    self.ids.insert(at, edit);
                    self.items.insert(at, value);
                    self.sizes[usize::from(edit.shard)] += 1;
                    *self.indexes = Indexes::default();
                }
            }
            _ => return Err("history partition edit does not name its stored slot".into()),
        }
        Ok(())
    }

    pub(super) fn remove_shard(&mut self, shard: u8) {
        if self.shard_len(shard) == 0 {
            return;
        }
        let ids = std::mem::take(&mut self.ids);
        let items = std::mem::take(&mut self.items);
        for (edit, item) in ids.into_iter().zip(items) {
            if edit.shard != shard {
                self.ids.push(edit);
                self.items.push(item);
            }
        }
        self.sizes[usize::from(shard)] = 0;
        *self.indexes = Indexes::default();
    }

    fn mark_edit(&mut self, at: usize) {
        let edit = self.ids[at];
        let item = &self.items[at];
        self.edits.entry(edit.id).or_insert_with(|| {
            (
                edit.shard,
                Before::Existing(journal::digest_value(item).ok()),
            )
        });
    }

    fn mark_removed(&mut self, edit: Edit) {
        self.edits
            .entry(edit.id)
            .or_insert((edit.shard, Before::Existing(None)));
        self.sizes[usize::from(edit.shard)] -= 1;
    }

    pub(super) fn remove(&mut self, at: usize) -> T {
        let edit = self.ids.remove(at);
        self.mark_removed(edit);
        *self.indexes = Indexes::default();
        self.items.remove(at)
    }

    pub(super) fn extract_if(&mut self, mut select: impl FnMut(&T) -> bool) -> Vec<T> {
        let selection: BTreeSet<_> = self
            .items
            .iter()
            .zip(&self.ids)
            .filter_map(|(value, edit)| select(value).then_some(edit.id))
            .collect();
        if selection.is_empty() {
            return Vec::new();
        }
        let ids = std::mem::take(&mut self.ids);
        let items = std::mem::take(&mut self.items);
        self.ids.reserve(ids.len() - selection.len());
        self.items.reserve(items.len() - selection.len());
        let mut removed = Vec::with_capacity(selection.len());
        for (edit, item) in ids.into_iter().zip(items) {
            if selection.contains(&edit.id) {
                self.mark_removed(edit);
                removed.push(item);
            } else {
                self.ids.push(edit);
                self.items.push(item);
            }
        }
        *self.indexes = Indexes::default();
        removed
    }

    pub(super) fn extend(&mut self, items: impl IntoIterator<Item = T>) {
        for item in items {
            self.push(item);
        }
    }
}

impl<T: Keyed> Slots<T> {
    #[cfg(unix)]
    pub(super) fn take_changes(&mut self) -> Option<BTreeSet<usize>> {
        self.indexes.changed.replace(BTreeSet::new())
    }

    fn mark(&mut self, at: usize) {
        if let Some(changed) = &mut self.indexes.changed {
            changed.insert(at);
        }
    }

    pub(super) fn retain(&mut self, keep: impl FnMut(&T) -> bool) {
        let mut keep = keep;
        drop(self.extract_if(|item| !keep(item)));
    }

    fn index(&self) -> &[(u64, usize)] {
        self.indexes.keys.get_or_init(|| {
            let mut index: Vec<_> = (self.items.iter().enumerate())
                .filter_map(|(at, item)| Some((item_hash(item)?, at)))
                .collect();
            index.sort_unstable();
            index
        })
    }

    pub(super) fn positions<'a>(
        &'a self,
        namespace: &'a str,
        key: &'a Value,
    ) -> impl Iterator<Item = usize> + 'a {
        let hash = key_hash(namespace, key);
        let index = self.index();
        let start = index.partition_point(|(h, _)| *h < hash);
        index[start..]
            .iter()
            .take_while(move |(h, _)| *h == hash)
            .map(|(_, at)| *at)
            .filter(move |at| {
                (self.items[*at].keyed()).is_some_and(|r| same_key(r, namespace, key))
            })
    }

    pub(super) fn find(&self, namespace: &str, key: &Value) -> Option<usize> {
        self.positions(namespace, key).next()
    }

    pub(super) fn push(&mut self, item: T) {
        let edit = Edit {
            id: self.next,
            shard: item.shard(),
        };
        self.next += 1;
        self.edits.insert(edit.id, (edit.shard, Before::New));
        self.push_at(edit, item);
    }

    fn push_at(&mut self, edit: Edit, item: T) {
        let at = self.items.len();
        self.mark(at);
        if let Some(index) = self.indexes.keys.get_mut()
            && let Some(hash) = item_hash(&item)
        {
            index.insert(index.partition_point(|e| *e < (hash, at)), (hash, at));
        }
        self.ids.push(edit);
        self.sizes[usize::from(edit.shard)] += 1;
        self.items.push(item);
    }

    pub(super) fn item_mut(&mut self, at: usize) -> ItemMut<'_, T> {
        let before = item_hash(&self.items[at]);
        ItemMut {
            slots: self,
            at,
            before,
        }
    }
}

#[cfg(unix)]
impl Slots<Digested<Passive>> {
    pub(super) fn digest_at(&mut self, at: usize) -> Result<u64, String> {
        self.items[at].digest()
    }
}

pub(super) struct ItemMut<'a, T: Keyed> {
    slots: &'a mut Slots<T>,
    at: usize,
    before: Option<u64>,
}

impl<T: Keyed> std::ops::Deref for ItemMut<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.slots.items[self.at]
    }
}

impl<T: Keyed> std::ops::DerefMut for ItemMut<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.slots.mark(self.at);
        self.slots.mark_edit(self.at);
        &mut self.slots.items[self.at]
    }
}

impl<T: Keyed> Drop for ItemMut<'_, T> {
    fn drop(&mut self) {
        if item_hash(&self.slots.items[self.at]) != self.before {
            self.slots.indexes.keys.take();
        }
    }
}

pub(super) fn same_key(registration: &Registration, namespace: &str, key: &Value) -> bool {
    key_observation::count();
    registration.namespace == namespace && registration.key == *key
}

fn item_hash(item: &impl Keyed) -> Option<u64> {
    item.keyed().map(|r| key_hash(&r.namespace, &r.key))
}

fn key_hash(namespace: &str, key: &Value) -> u64 {
    key_observation::count();
    let mut hasher = DefaultHasher::new();
    namespace.hash(&mut hasher);
    value_hash(key, &mut hasher);
    hasher.finish()
}

fn value_hash(value: &Value, hasher: &mut DefaultHasher) {
    match value {
        Value::Null => 0u8.hash(hasher),
        Value::Bool(b) => (1u8, b).hash(hasher),
        Value::Number(n) => match (n.as_u64(), n.as_i64(), n.as_f64()) {
            (Some(u), _, _) => (2u8, u).hash(hasher),
            (None, Some(i), _) => (3u8, i).hash(hasher),
            (None, None, f) => (4u8, f.map(|f| (f + 0.0).to_bits())).hash(hasher),
        },
        Value::String(s) => (5u8, s).hash(hasher),
        Value::Array(xs) => {
            (6u8, xs.len()).hash(hasher);
            xs.iter().for_each(|x| value_hash(x, hasher));
        }
        Value::Object(map) => {
            let sum = map.iter().fold(0u64, |sum, (k, v)| {
                let mut entry = DefaultHasher::new();
                k.hash(&mut entry);
                value_hash(v, &mut entry);
                sum.wrapping_add(entry.finish())
            });
            (7u8, map.len(), sum).hash(hasher);
        }
    }
}

#[cfg(all(test, unix))]
mod key_observation {
    pub(super) use super::tests::count;
}

#[cfg(not(all(test, unix)))]
mod key_observation {
    #[inline(always)]
    pub(super) fn count() {}
}

#[cfg(all(test, unix))]
pub(super) mod tests {
    thread_local! {
        static KEY_WORK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    pub(super) fn count() {
        KEY_WORK.with(|n| n.set(n.get() + 1));
    }

    pub(in super::super) fn key_work() -> usize {
        KEY_WORK.with(std::cell::Cell::get)
    }
}
