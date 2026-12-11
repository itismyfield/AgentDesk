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

pub(super) struct Slots<T> {
    items: Vec<T>,
    index: OnceLock<Arc<Vec<(u64, usize)>>>,
}

impl<T> Default for Slots<T> {
    fn default() -> Self {
        Vec::new().into()
    }
}

impl<T: Clone> Clone for Slots<T> {
    fn clone(&self) -> Self {
        Self {
            items: self.items.clone(),
            index: self.index.clone(),
        }
    }
}

impl<T> From<Vec<T>> for Slots<T> {
    fn from(items: Vec<T>) -> Self {
        Self {
            items,
            index: OnceLock::new(),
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
        self.index.take();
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
    fn index(&self) -> &[(u64, usize)] {
        self.index.get_or_init(|| {
            let mut index: Vec<_> = (self.items.iter().enumerate())
                .filter_map(|(at, item)| Some((item_hash(item)?, at)))
                .collect();
            index.sort_unstable();
            Arc::new(index)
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
        if let Some(index) = self.index.get_mut()
            && let Some(hash) = item_hash(&item)
        {
            let index = Arc::make_mut(index);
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
            self.slots.index.take();
        }
    }
}

pub(super) fn same_key(registration: &Registration, namespace: &str, key: &Value) -> bool {
    registration.namespace == namespace && registration.key == *key
}

fn item_hash(item: &impl Keyed) -> Option<u64> {
    item.keyed().map(|r| key_hash(&r.namespace, &r.key))
}

fn key_hash(namespace: &str, key: &Value) -> u64 {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::Cell;

    const ITEMS: usize = 7000;

    thread_local! {
        static KEYED: Cell<usize> = const { Cell::new(0) };
    }

    #[derive(Clone)]
    struct Counted(Registration);

    impl Keyed for Counted {
        fn keyed(&self) -> Option<&Registration> {
            KEYED.with(|n| n.set(n.get() + 1));
            Some(&self.0)
        }
    }

    fn counted(nonce: usize) -> Counted {
        Counted(Registration {
            namespace: "slots-test".into(),
            key: json!({"attempt": {"nonce": format!("passive-{nonce}")}}),
            frame: Frame::new("ann", "synthetic"),
            source: None,
            native_settlement: None,
        })
    }

    fn keyed_calls<R>(work: impl FnOnce() -> R) -> (R, usize) {
        let before = KEYED.with(Cell::get);
        let out = work();
        (out, KEYED.with(Cell::get) - before)
    }

    fn linear(items: &[Counted], namespace: &str, key: &Value) -> Option<usize> {
        items
            .iter()
            .position(|item| item.keyed().is_some_and(|r| same_key(r, namespace, key)))
    }

    fn probes() -> Vec<Value> {
        (0..80)
            .map(|at| match at % 4 {
                3 => json!({"attempt": {"nonce": "absent"}}),
                _ => json!({"attempt": {"nonce": format!("passive-{}", at * 87)}}),
            })
            .collect()
    }

    fn lookups_and_a_write(
        find: impl Fn(&str, &Value) -> Option<usize>,
        write: impl FnOnce(),
    ) -> Vec<Option<usize>> {
        let mut found: Vec<_> = probes().iter().map(|key| find("slots-test", key)).collect();
        write();
        found.push(find("slots-test", &counted(ITEMS).0.key));
        found
    }

    #[test]
    fn eighty_lookups_and_a_write_over_7000_items_stay_below_a_linear_scan() {
        let items: Vec<Counted> = (0..ITEMS).map(counted).collect();
        let reference = std::cell::RefCell::new(items.clone());
        let (expected, linear_work) = keyed_calls(|| {
            lookups_and_a_write(
                |namespace, key| linear(&reference.borrow(), namespace, key),
                || reference.borrow_mut().push(counted(ITEMS)),
            )
        });
        let slots = std::cell::RefCell::new(Slots::from(items));
        let (indexed, indexed_work) = keyed_calls(|| {
            lookups_and_a_write(
                |namespace, key| slots.borrow().find(namespace, key),
                || slots.borrow_mut().push(counted(ITEMS)),
            )
        });
        assert_eq!(indexed, expected);
        assert!(linear_work >= 80 * ITEMS / 2, "linear did {linear_work}");
        assert!(
            indexed_work < 2 * ITEMS,
            "indexed did {indexed_work} keyed calls, linear did {linear_work}"
        );
    }
}
