use uuid::Uuid;

use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
use crate::domain::provider::ProviderKind;
use crate::services::hosted_launch::HostedLaunchEndpoint;
use crate::services::session_host::ServerWitness;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Driver {
    Disabled,
    Acp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedStdio {
    pub logical_channel: u64,
    pub core: Option<RelayCore>,
    pub owner: HostedOwner,
    pub identity: SessionIdentityKind,
    pub execution_nonce: Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayCore {
    pub endpoint: HostedLaunchEndpoint,
    pub witness: Option<ServerWitness>,
}

impl RecordedStdio {
    pub fn nonce(&self) -> String {
        self.execution_nonce.simple().to_string()
    }

    pub fn endpoint(&self) -> Option<&HostedLaunchEndpoint> {
        self.core.as_ref().map(|core| &core.endpoint)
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
