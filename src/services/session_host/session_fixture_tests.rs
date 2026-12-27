use super::{HostKind, registry::session_core_rig_tests::FakeCore};
use crate::db::dispatched_sessions::hosted_execution::{
    ExpectedExecution, HostedState, test_support,
};
use std::path::{Path, PathBuf};
pub const NODE: &str = "mac-mini";
pub const KEY: &str = "core";
pub const SESSION: &str = "agentdesk";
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
