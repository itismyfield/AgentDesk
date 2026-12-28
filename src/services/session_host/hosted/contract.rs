use super::observe::RestoreUnverified;
use crate::utils::process_image::provenance::StartIdentity;
use std::path::PathBuf;
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ServerWitness {
    pub socket: PathBuf,
    pub pid: u32,
    pub start: StartIdentity,
}

#[cfg(any(test, feature = "test-support"))]
impl ServerWitness {
    pub fn for_test(pid: u32) -> Self {
        Self {
            socket: "/tmp/core-test.sock".into(),
            pid,
            start: StartIdentity::Darwin {
                seconds: 1_000,
                micros: 0,
            },
        }
    }
}

pub type Witnessed = Result<ServerWitness, RestoreUnverified>;
