use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::services::discord) enum Transition {
    Started,
    Changed(&'static str),
    Continuing,
    Ended(&'static str),
    Quiet,
}

impl Transition {
    pub(in crate::services::discord) fn warns(self) -> bool {
        matches!(self, Self::Started | Self::Changed(_))
    }
}

struct Entry {
    state: &'static str,
    reason: Option<String>,
    seen: Instant,
}

#[derive(Default)]
pub(in crate::services::discord) struct TransitionLog(Mutex<HashMap<String, Entry>>);

impl TransitionLog {
    pub(in crate::services::discord) fn record(
        &self,
        key: &str,
        state: Option<(&'static str, Option<String>)>,
        now: Instant,
    ) -> Transition {
        let mut states = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((state, reason)) = state else {
            return match states.remove(key) {
                Some(previous) => Transition::Ended(previous.state),
                None => Transition::Quiet,
            };
        };
        let entry = Entry {
            state,
            reason,
            seen: now,
        };
        match states.insert(key.to_owned(), entry) {
            None => Transition::Started,
            Some(previous) if previous.state == state => Transition::Continuing,
            Some(previous) => Transition::Changed(previous.state),
        }
    }

    pub(in crate::services::discord) fn reasons(
        &self,
        fresh: Duration,
        now: Instant,
    ) -> Vec<String> {
        let mut states = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        states.retain(|_, entry| now.saturating_duration_since(entry.seen) <= fresh);
        let mut reasons: Vec<String> = states.values().filter_map(|e| e.reason.clone()).collect();
        reasons.sort();
        reasons
    }
}
