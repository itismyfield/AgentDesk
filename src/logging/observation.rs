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
        let mut recent = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(previous) = recent.states.get_mut(&key) {
            return record(previous, state);
        }
        if recent.states.len() == CAPACITY
            && let Some(oldest) = recent.order.pop_front()
        {
            recent.states.remove(&oldest);
        }
        recent.order.push_back(key.clone());
        recent.states.insert(key, Some(state));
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
    ($change:expr, $level:ident, $($fields:tt)+) => {
        $crate::log_observation!($change, $level, target: module_path!(), $($fields)+);
    };
}
