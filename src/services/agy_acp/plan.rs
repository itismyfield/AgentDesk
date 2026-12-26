use uuid::Uuid;

use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
#[cfg(unix)]
use crate::services::herdr_launch::HerdrLaunchEndpoint;
use crate::services::provider::ProviderKind;
#[cfg(unix)]
use crate::services::session_host::ServerWitness;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Driver {
    Disabled,
    Acp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedStdio {
    pub logical_channel: u64,
    #[cfg(unix)]
    pub endpoint: HerdrLaunchEndpoint,
    pub owner: HostedOwner,
    pub identity: SessionIdentityKind,
    pub execution_nonce: Uuid,
    #[cfg(unix)]
    pub witness: ServerWitness,
}

impl RecordedStdio {
    pub fn nonce(&self) -> String {
        self.execution_nonce.simple().to_string()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionPlan {
    pub driver: Driver,
    pub recorded: Option<RecordedStdio>,
}

pub fn allows_input(enabled: bool, provider: &ProviderKind) -> bool {
    enabled && *provider == ProviderKind::Antigravity
}

pub fn independent_task(provider: &ProviderKind, text: &str) -> bool {
    *provider == ProviderKind::Antigravity && text.starts_with("DISPATCH:")
}

impl ExecutionPlan {
    pub fn select(enabled: bool, eligible: bool, host: Option<RecordedStdio>) -> Self {
        let driver = if enabled && eligible {
            Driver::Acp
        } else {
            Driver::Disabled
        };
        let recorded = host.filter(|_| driver == Driver::Acp);
        Self { driver, recorded }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_channel_input_uses_acp_only_while_it_is_enabled() {
        use Driver::{Acp, Disabled};
        use ProviderKind::{Antigravity, Claude};
        for (enabled, provider, expected) in [
            (true, Antigravity, Acp),
            (false, Antigravity, Disabled),
            (true, Claude, Disabled),
        ] {
            let eligible = allows_input(enabled, &provider);
            assert_eq!(eligible, expected == Driver::Acp);
            assert_eq!(
                ExecutionPlan::select(enabled, eligible, None).driver,
                expected
            );
        }
    }
}
