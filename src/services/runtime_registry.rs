//! Shared access to the provider runtimes published by Discord.

use std::sync::{Arc, OnceLock};

use futures::future::BoxFuture;
use serde_json::Value;
use sqlx::PgPool;

use crate::domain::agent_handoff::AgentHandoffChannelKind;
use crate::services::turn_orchestrator::ChannelMailboxHandle;

pub trait AgentHandoffPort {
    fn start_js_handoff_turn<'a>(
        &'a self,
        pg_pool: &'a PgPool,
        from_agent_id: &'a str,
        to_agent_id: &'a str,
        prompt: &'a str,
        channel_kind: AgentHandoffChannelKind,
        prefix: bool,
    ) -> BoxFuture<'a, Result<Value, (u16, String)>>;
}

pub trait OwnerInputRuntimePort: Send + Sync {
    fn owner_mailbox<'a>(
        &'a self,
        provider: &'a str,
        channel: u64,
    ) -> BoxFuture<'a, Result<ChannelMailboxHandle, String>>;

    fn owner_runtime_pool<'a>(
        &'a self,
        provider: &'a str,
        channel: u64,
    ) -> BoxFuture<'a, Result<PgPool, String>>;

    fn wake_owner<'a>(&'a self, provider: &'a str, channel: u64) -> BoxFuture<'a, ()>;
}

pub trait RuntimeRegistryPort: AgentHandoffPort + OwnerInputRuntimePort {}

type RegistryAccessor = fn() -> Option<Arc<dyn RuntimeRegistryPort>>;
static REGISTRY_ACCESSOR: OnceLock<RegistryAccessor> = OnceLock::new();

pub fn install_runtime_registry_accessor(accessor: RegistryAccessor) {
    REGISTRY_ACCESSOR.get_or_init(|| accessor);
}

pub fn published_runtime_registry() -> Option<Arc<dyn RuntimeRegistryPort>> {
    REGISTRY_ACCESSOR.get()?()
}
