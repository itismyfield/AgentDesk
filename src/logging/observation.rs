use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::sync::{Mutex, PoisonError};

const CAPACITY: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    First,
    Changed,
    Repeated,
}

pub fn record<T: PartialEq>(previous: &mut Option<T>, state: T) -> Change {
    if previous.as_ref() == Some(&state) {
        Change::Repeated
    } else if previous.replace(state).is_some() {
        Change::Changed
    } else {
        Change::First
    }
}

struct Recent<K, T> {
    states: HashMap<K, Option<T>>,
    order: VecDeque<K>,
}

/// Remembers one state per key, evicting the oldest inserted key at capacity.
pub struct Observations<K, T>(Mutex<Recent<K, T>>);

impl<K, T> Default for Observations<K, T> {
    fn default() -> Self {
        Self(Mutex::new(Recent {
            states: HashMap::new(),
            order: VecDeque::new(),
        }))
    }
}

impl<K: Clone + Eq + Hash, T: PartialEq> Observations<K, T> {
    pub fn record(&self, key: K, state: T) -> Change {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .record(key, state)
    }

    /// Drops stale keys and records the current observations under the same lock.
    pub fn retain_and_record(
        &self,
        mut keep: impl FnMut(&K) -> bool,
        current: impl IntoIterator<Item = (K, T)>,
    ) -> Vec<Change> {
        let mut recent = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Recent { states, order } = &mut *recent;
        states.retain(|key, _| keep(key));
        order.retain(|key| states.contains_key(key));
        current
            .into_iter()
            .map(|(key, state)| recent.record(key, state))
            .collect()
    }
}

impl<K: Clone + Eq + Hash, T: PartialEq> Recent<K, T> {
    fn record(&mut self, key: K, state: T) -> Change {
        if let Some(previous) = self.states.get_mut(&key) {
            return record(previous, state);
        }
        if self.states.len() == CAPACITY
            && let Some(oldest) = self.order.pop_front()
        {
            self.states.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.states.insert(key, Some(state));
        Change::First
    }
}

#[macro_export]
macro_rules! log_observation {
    ($change:expr, $level:ident, target: $target:expr, $($fields:tt)+) => {
        if $change == $crate::logging::observation::Change::Repeated {
            tracing::event!(target: $target, tracing::Level::DEBUG, $($fields)+);
        } else {
            tracing::event!(target: $target, tracing::Level::$level, $($fields)+);
        }
    };
}

pub use log_observation;
