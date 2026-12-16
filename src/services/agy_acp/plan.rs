//! The execution plan chosen once at the adapter boundary. It reads and writes nothing; every
//! consumer of a turn (the stream driver, the turn host, the host create) receives this value.

use uuid::Uuid;

use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
use crate::services::herdr_launch::HerdrLaunchEndpoint;
use crate::services::provider::ProviderKind;
use crate::services::session_host::ServerWitness;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Driver {
    /// `agy --print`.
    Print,
    /// The resident `agy acp` client.
    Acp,
}

/// The `recorded_stdio` capability: a host pane runs the relay that owns the provider's pipes.
/// Every field is fixed before launch; a create that names anything else is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedStdio {
    pub logical_channel: u64,
    pub endpoint: HerdrLaunchEndpoint,
    /// The destination's canonical owner and its identity kind.
    pub owner: HostedOwner,
    pub identity: SessionIdentityKind,
    pub execution_nonce: Uuid,
    /// The host server the plan was read from; only it may receive the create.
    pub witness: ServerWitness,
}

impl RecordedStdio {
    /// The nonce as Herdr names executions.
    pub fn nonce(&self) -> String {
        self.execution_nonce.simple().to_string()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionPlan {
    pub driver: Driver,
    /// `None`: the existing direct child (Windows, or no recorded host was offered).
    pub recorded: Option<RecordedStdio>,
}

pub fn allows_input(enabled: bool, provider: &ProviderKind, dispatch: bool) -> bool {
    enabled && *provider == ProviderKind::Antigravity && !dispatch
}

pub fn separate_call(provider: &ProviderKind, text: &str, apart: bool) -> bool {
    *provider == ProviderKind::Antigravity && (apart || text.starts_with("DISPATCH:"))
}

impl ExecutionPlan {
    /// `enabled` is the boot switch, `eligible` the turn's own ACP admission, `host` a recorded
    /// placement its caller already read. Off or ineligible is `--print` with no host.
    pub fn select(enabled: bool, eligible: bool, host: Option<RecordedStdio>) -> Self {
        let driver = if enabled && eligible {
            Driver::Acp
        } else {
            Driver::Print
        };
        let recorded = host.filter(|_| driver == Driver::Acp && cfg!(unix));
        Self { driver, recorded }
    }
}

#[cfg(all(unix, any(test, feature = "test-support")))]
pub fn enable_for_test() -> impl Drop {
    use std::sync::atomic::Ordering::Relaxed;
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            super::ENABLED.store(self.0, Relaxed);
        }
    }
    Restore(super::ENABLED.swap(true, Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_input_uses_acp_regardless_of_author_but_dispatch_does_not() {
        for (enabled, provider, text, apart, expected) in [
            (true, ProviderKind::Antigravity, "channel", false, Driver::Acp),
            (true, ProviderKind::Antigravity, "DISPATCH: task", false, Driver::Print),
            (true, ProviderKind::Antigravity, "standalone", true, Driver::Print),
            (false, ProviderKind::Antigravity, "channel", false, Driver::Print),
            (true, ProviderKind::Claude, "channel", false, Driver::Print),
        ] {
            let dispatch = separate_call(&provider, text, apart);
            let eligible = allows_input(enabled, &provider, dispatch);
            assert_eq!(eligible, expected == Driver::Acp);
            assert_eq!(
                ExecutionPlan::select(enabled, eligible, None).driver,
                expected
            );
        }
    }
}
