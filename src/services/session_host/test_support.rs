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

pub fn inject_liveness(session: HostSessionRef<'_>, liveness: Option<HostLiveness>) {
    let key = (session.kind, session.name.to_string());
    match liveness {
        Some(value) => injected().insert(key, value),
        None => injected().remove(&key),
    };
}

pub(crate) fn injected_liveness(session: HostSessionRef<'_>) -> Option<HostLiveness> {
    injected()
        .get(&(session.kind, session.name.to_string()))
        .copied()
}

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

#[must_use = "the injected answer is cleared when this guard is dropped"]
pub struct InjectedPresenceGuard {
    key: (HostKind, String),
}

impl InjectedPresenceGuard {
    pub fn set(session: HostSessionRef<'_>, presence: HostPresence) -> Self {
        Self::sequence(session, [presence])
    }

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
pub mod session_fixture_tests {
    use super::super::{HostKind, registry::session_core_rig_tests::FakeCore};
    use crate::db::dispatched_sessions::hosted_execution::{
        ExpectedExecution, HostedState, test_support,
    };
    use std::path::{Path, PathBuf};
    pub const NODE: &str = "mac-mini";
    pub const KEY: &str = "core";
    pub const SESSION: &str = "adk-1";
    pub const PANE: &str = "t0";
    pub struct SessionFixture {
        pub core: FakeCore,
        expected: ExpectedExecution,
        socket: PathBuf,
    }
    impl SessionFixture {
        pub fn start() -> Self {
            let core = FakeCore::start(HostKind::HerdrCore);
            let mut owner = test_support::owner("1");
            owner.owner_node = NODE.into();
            let mut record = test_support::record(&owner, "fixture", HostedState::Bound);
            let _guard = core.take_over(&mut record, &[]);
            let socket = core.socket();
            core.world().sessions[0].report("idle");
            Self {
                core,
                expected: record.expected.unwrap(),
                socket,
            }
        }
        pub fn socket(&self) -> &Path {
            &self.socket
        }
        pub fn expected(&self, nonce: &str) -> ExpectedExecution {
            ExpectedExecution {
                binding_nonce: nonce.to_owned(),
                ..self.expected.clone()
            }
        }
        pub fn end(&self) {
            self.core.world().sessions[0].end(None);
        }
        pub fn register(&self) -> crate::config::session_hosts::ForcedSessionHosts {
            crate::config::session_hosts::force_at_for_test(
                Some(NODE),
                &[(1, NODE)],
                self.socket(),
                Some(KEY),
            )
        }
        pub fn thread_installer(&self) -> impl Fn() + Send + Sync + 'static {
            self.core.thread_installer(
                (NODE, "1", &crate::services::provider::ProviderKind::Claude),
                &[],
            )
        }
        pub fn reads(&self) -> usize {
            self.core
                .world()
                .calls
                .iter()
                .filter(|m| *m == "terminal.get")
                .count()
        }
        pub fn keys(&self) -> Vec<String> {
            self.core.world().sessions[0].keys.clone()
        }
    }
}
