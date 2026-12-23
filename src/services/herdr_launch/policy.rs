//! The durable grant owner is supplied separately from the socket and its checker.

use std::future::Future;
use std::pin::Pin;

mod endpoint {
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

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum HerdrPlacement {
        Workspace,
        ParentTab {
            workspace_id: String,
            parent: ParentExecutionIdentity,
        },
    }
}
use crate::services::session_host::policy::permit::{CreatePermit, LaunchAdmissionGrant};
pub use endpoint::{HerdrLaunchEndpoint, HerdrPlacement, ParentExecutionIdentity};

pub type PermitFuture<'a> = Pin<Box<dyn Future<Output = Result<CreatePermit, String>> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Eq)]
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

#[cfg(any(test, feature = "test-support"))]
pub mod fixture {
    use super::*;
    use crate::services::session_host::ServerWitness;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Default)]
    pub struct Grants(Mutex<HashMap<(HerdrLaunchEndpoint, String), LaunchAdmissionGrant>>);

    #[async_trait::async_trait]
    impl LaunchGrantStore for Grants {
        async fn load(
            &self,
            endpoint: &HerdrLaunchEndpoint,
            nonce: &str,
        ) -> Result<Option<LaunchAdmissionGrant>, String> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .get(&(endpoint.clone(), nonce.into()))
                .cloned())
        }

        async fn save(&self, grant: LaunchAdmissionGrant) -> Result<(), String> {
            let mut grants = self.0.lock().unwrap();
            let key = (
                grant.endpoint_for_test().clone(),
                grant.nonce_for_test().into(),
            );
            if grants.get(&key).is_some_and(|current| current != &grant) {
                return Err("conflicting fixture grant".into());
            }
            grants.insert(key, grant);
            Ok(())
        }
    }

    pub fn witness(endpoint: &HerdrLaunchEndpoint, pid: u32) -> ServerWitness {
        let mut witness = ServerWitness::for_test(pid);
        witness.socket = endpoint.socket_addr.clone().into();
        witness
    }

    pub fn permit(endpoint: &HerdrLaunchEndpoint, pid: u32) -> PermitFuture<'_> {
        Box::pin(async move {
            Ok(
                crate::services::session_host::policy::permit::create_for_test(
                    endpoint.clone(),
                    witness(endpoint, pid),
                ),
            )
        })
    }
}
