use super::model::HostKind;
use crate::services::agent_protocol::RuntimeHandoffKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostWitness {
    Absent,
    Known {
        kind: HostKind,
        target: Option<String>,
    },
    Unrecognized(String),
    ReadFailed(String),
    LegacyRow,
    NoRow,
    RowConflict(String),
    Retired(Box<HostWitness>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionTargetEvidence {
    pub session_key: Option<String>,
    pub session_name: Option<String>,
    pub session_record: HostWitness,
    pub host_marker: HostWitness,
    pub durable_runtime_kind: Option<RuntimeHandoffKind>,
    pub runtime_kind_marker: Option<RuntimeHandoffKind>,
}

impl SessionTargetEvidence {
    pub fn unread() -> Self {
        let unread = || HostWitness::ReadFailed("not read".to_string());
        Self {
            session_key: None,
            session_name: None,
            session_record: unread(),
            host_marker: unread(),
            durable_runtime_kind: None,
            runtime_kind_marker: None,
        }
    }
}
