//! The durable grant owner is supplied separately from the socket and its checker.

use std::future::Future;
use std::pin::Pin;

use super::HerdrCreateOutcome;
/// A configured Herdr endpoint; no field falls back to a default socket, session or pane.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct HerdrLaunchEndpoint {
    pub execution_node: String,
    pub config_key: String,
    pub socket_addr: String,
    pub herdr_session: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParentExecutionIdentity {
    pub pane: String,
    pub provider: String,
    pub nonce: String,
    pub root: (u32, String),
    pub process: (u32, String),
}

use crate::services::session_host::policy::permit::{CreatePermit, LaunchAdmissionGrant};

pub type PermitFuture<'a> = Pin<Box<dyn Future<Output = Result<CreatePermit, String>> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HerdrPlacement {
    Workspace,
    ParentTab {
        workspace_id: String,
        parent: ParentExecutionIdentity,
    },
}

pub struct UserDefaultCreateRequest {
    pub placement: HerdrPlacement,
    pub endpoint: HerdrLaunchEndpoint,
    pub label: String,
    pub nonce: String,
    pub cwd: std::path::PathBuf,
    pub command: String,
    pub permit: CreatePermit,
}

#[async_trait::async_trait]
pub trait LaunchGrantStore: Send + Sync {
    async fn load(
        &self,
        endpoint: &HerdrLaunchEndpoint,
        nonce: &str,
    ) -> Result<Option<LaunchAdmissionGrant>, String>;
    /// Success acknowledges durable recording of this exact grant; failures grant no authority.
    async fn save(&self, grant: LaunchAdmissionGrant) -> Result<(), String>;
}

pub struct UnintroducedGrantStore;
#[async_trait::async_trait]
impl LaunchGrantStore for UnintroducedGrantStore {
    async fn load(
        &self,
        _: &HerdrLaunchEndpoint,
        _: &str,
    ) -> Result<Option<LaunchAdmissionGrant>, String> {
        Err("launch admission grant store is not introduced".into())
    }
    async fn save(&self, _: LaunchAdmissionGrant) -> Result<(), String> {
        Err("launch admission grant store is not introduced".into())
    }
}
pub static UNINTRODUCED: UnintroducedGrantStore = UnintroducedGrantStore;

pub(crate) fn unsupported_create() -> HerdrCreateOutcome {
    HerdrCreateOutcome::NotSent("user-default create adapter unavailable".into())
}
