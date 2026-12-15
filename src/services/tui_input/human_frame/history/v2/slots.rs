use super::*;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::OnceLock;

pub(super) trait Keyed {
    fn keyed(&self) -> Option<&Registration>;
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
}

#[derive(Default)]
struct Indexes {
    keys: OnceLock<Vec<(u64, usize)>>,
}

pub(super) struct Slots<T> {
    items: Vec<T>,
    indexes: Box<Indexes>,
}

impl<T> Default for Slots<T> {
    fn default() -> Self {
        Vec::new().into()
    }
}

impl<T> From<Vec<T>> for Slots<T> {
    fn from(items: Vec<T>) -> Self {
        Self {
            items,
            indexes: Box::default(),
        }
    }
}

impl<T> FromIterator<T> for Slots<T> {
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

impl<T> std::ops::DerefMut for Slots<T> {
    fn deref_mut(&mut self) -> &mut Vec<T> {
        *self.indexes = Indexes::default();
        &mut self.items
    }
}

impl<T: Serialize> Serialize for Slots<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.items.serialize(serializer)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Slots<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Vec::deserialize(deserializer).map(Self::from)
    }
}

impl<T: Keyed> Slots<T> {
    pub(super) fn retain(&mut self, keep: impl FnMut(&T) -> bool) {
        let before = self.items.len();
        self.items.retain(keep);
        if self.items.len() != before {
            *self.indexes = Indexes::default();
        }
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
        let at = self.items.len();
        if let Some(index) = self.indexes.keys.get_mut()
            && let Some(hash) = item_hash(&item)
        {
            index.insert(index.partition_point(|e| *e < (hash, at)), (hash, at));
        }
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

impl Slots<Digested<Passive>> {
    pub(super) fn digest_at(&mut self, at: usize) -> Result<u64, String> {
        self.items[at].digest()
    }
}

impl Snapshot {
    pub(super) fn write(&self, out: impl std::io::Write) -> std::io::Result<()> {
        let mut out = std::io::BufWriter::with_capacity(1 << 16, out);
        serde_json::to_writer(&mut out, self)?;
        std::io::Write::flush(&mut out)
    }
    pub(super) fn digest(&self) -> Result<blake3::Hash, String> {
        let mut hasher = blake3::Hasher::new();
        self.write(&mut hasher).map_err(|e| e.to_string())?;
        digest_observation::record_digest(&hasher);
        Ok(hasher.finalize())
    }
    pub(super) fn shape(&mut self) -> Result<u64, String> {
        let mut parts = vec![
            u64::from(self.version),
            encoded_digest(&self.live)?,
            encoded_digest(&self.planned)?,
        ];
        for at in 0..self.passive.len() {
            parts.push(self.passive.digest_at(at)?);
        }
        let bytes: Vec<u8> = parts.into_iter().flat_map(u64::to_le_bytes).collect();
        Ok(digest(&bytes))
    }
    pub(super) fn locate(
        &self,
        namespace: &str,
        key: &Value,
    ) -> Option<(&Registration, Option<&Entry>)> {
        if let Some(at) = self.live.find(namespace, key) {
            return Some((&self.live[at].registration, Some(&self.live[at].entry)));
        }
        if let Some(at) = self.planned.find(namespace, key) {
            return Some((&self.planned[at], None));
        }
        let passive = &self.passive[self.passive.find(namespace, key)?];
        Some((passive.registration.as_ref()?, passive.entry.as_ref()))
    }
    pub(super) fn abandoned(&self, namespace: &str, key: &Value) -> bool {
        (self.passive.positions(namespace, key))
            .any(|at| self.passive[at].state == collision::ABANDONED)
    }
    pub(super) fn entries(&self) -> impl Iterator<Item = (Option<&Registration>, &Entry)> {
        self.live
            .iter()
            .map(|b| (Some(&b.registration), &b.entry))
            .chain(
                self.passive
                    .iter()
                    .filter_map(|p| p.entry.as_ref().map(|e| (p.registration.as_ref(), e))),
            )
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
