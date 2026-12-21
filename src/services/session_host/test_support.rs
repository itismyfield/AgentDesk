//! Test-only injected host observations keyed by host kind and session name.
//! Real probes are time-bounded and flip under load, so a test states the answer.

use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex, MutexGuard};

use super::model::{HostKind, HostLiveness, HostPresence, HostSessionRef};

type Injected = HashMap<(HostKind, String), HostLiveness>;

static INJECTED_LIVENESS: LazyLock<Mutex<Injected>> = LazyLock::new(Mutex::default);
type InjectedPresence = HashMap<(HostKind, String), VecDeque<HostPresence>>;
static INJECTED_PRESENCE: LazyLock<Mutex<InjectedPresence>> = LazyLock::new(Mutex::default);

fn injected() -> MutexGuard<'static, Injected> {
    INJECTED_LIVENESS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

/// Force (or clear, with `None`) the liveness answer for one hosted session.
pub fn inject_liveness(session: HostSessionRef<'_>, liveness: Option<HostLiveness>) {
    let key = (session.kind, session.name.to_string());
    match liveness {
        Some(value) => injected().insert(key, value),
        None => injected().remove(&key),
    };
}

/// The injected answer for exactly this host kind and name.
pub(crate) fn injected_liveness(session: HostSessionRef<'_>) -> Option<HostLiveness> {
    injected()
        .get(&(session.kind, session.name.to_string()))
        .copied()
}

/// RAII form of [`inject_liveness`]; clears on drop, including on unwind.
#[must_use = "the injected answer is cleared when this guard is dropped"]
pub struct InjectedLivenessGuard {
    kind: HostKind,
    name: String,
}

impl InjectedLivenessGuard {
    pub fn set(session: HostSessionRef<'_>, liveness: HostLiveness) -> Self {
        inject_liveness(session, Some(liveness));
        Self {
            kind: session.kind,
            name: session.name.to_string(),
        }
    }
}

impl Drop for InjectedLivenessGuard {
    fn drop(&mut self) {
        let session = HostSessionRef {
            kind: self.kind,
            name: &self.name,
        };
        inject_liveness(session, None);
    }
}

/// The injected presence answer for exactly this host kind and name.
pub(crate) fn injected_presence(session: HostSessionRef<'_>) -> Option<HostPresence> {
    let mut injected = INJECTED_PRESENCE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let observations = injected.get_mut(&(session.kind, session.name.to_string()))?;
    if observations.len() > 1 {
        observations.pop_front()
    } else {
        observations.front().copied()
    }
}

/// Forces the presence answer for one hosted session until dropped, including on unwind.
#[must_use = "the injected answer is cleared when this guard is dropped"]
pub struct InjectedPresenceGuard {
    key: (HostKind, String),
}

impl InjectedPresenceGuard {
    pub fn set(session: HostSessionRef<'_>, presence: HostPresence) -> Self {
        Self::sequence(session, [presence])
    }

    /// Returns each answer once, then repeats the last answer until dropped.
    pub fn sequence(
        session: HostSessionRef<'_>,
        presence: impl IntoIterator<Item = HostPresence>,
    ) -> Self {
        let key = (session.kind, session.name.to_string());
        let mut injected = INJECTED_PRESENCE
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        injected.insert(key.clone(), presence.into_iter().collect());
        Self { key }
    }
}

impl Drop for InjectedPresenceGuard {
    fn drop(&mut self) {
        let mut injected = INJECTED_PRESENCE
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        injected.remove(&self.key);
    }
}

#[cfg(unix)]
#[path = "test_support/fake_tmux_tests.rs"]
mod fake_tmux;
#[cfg(unix)]
pub use fake_tmux::FakeTmux;
