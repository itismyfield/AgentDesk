use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::domain::host_observation::{RETIRED_HOST, hosts_sessions};
use std::path::Path;

pub const HOSTED_EXECUTION_SCHEMA: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostedState {
    Pending,
    Bound,
    Retired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostedOwner {
    pub provider: String,
    pub discord_token_hash: String,
    pub channel_id: String,
    pub logical_key: String,
    pub owner_node: String,
    pub runtime_root: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostedLocation {
    pub host: String,
    pub execution_node: String,
    pub endpoint_config_key: String,
    pub socket_addr: String,
    pub named_session: String,
    pub pane_id: String,
}

impl HostedLocation {
    pub fn is_at(&self, endpoint: (&str, &str, &str, &Path), session_name: &str) -> bool {
        self.on_endpoint(endpoint) && self.named_session == session_name
    }

    pub fn on_endpoint(&self, (host, node, key, socket): (&str, &str, &str, &Path)) -> bool {
        self.host == host
            && self.execution_node == node
            && self.endpoint_config_key == key
            && self.socket_addr == socket.to_string_lossy()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostedLaunch {
    pub host: String,
    pub endpoint_config_key: String,
    pub socket_addr: String,
    pub model: Option<String>,
    pub effort: Option<String>,
}

impl HostedLaunch {
    pub fn on_endpoint(&self, host: &str, key: &str, socket: &str) -> bool {
        self.host == host && self.endpoint_config_key == key && self.socket_addr == socket
    }

    pub fn starts_ultra(&self) -> bool {
        self.effort.as_deref() == Some("ultra")
    }
}

pub use crate::domain::host_observation::ProcessStamp;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedExecution {
    pub binding_provider: String,
    pub binding_nonce: String,
    pub root: ProcessStamp,
    pub provider_process: ProcessStamp,
    pub provenance: String,
}

impl ExpectedExecution {
    pub fn created(owner: &HostedOwner, nonce: &str, process: ProcessStamp) -> Self {
        Self {
            binding_provider: owner.provider.clone(),
            binding_nonce: nonce.to_owned(),
            root: process.clone(),
            provider_process: process,
            provenance: "created by this launch".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRef {
    pub runtime_root: String,
    pub channel: String,
    pub provider: String,
    pub logical_key: String,
    pub execution_nonce: String,
    #[serde(deserialize_with = "present")]
    pub initial_source: Option<String>,
    #[serde(deserialize_with = "present")]
    pub baseline_event_seq: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdoptedSource {
    pub session_id: String,
    pub path: String,
    pub file: (u64, u64),
    pub delivery_start: u64,
    pub prefix_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalAdoption {
    pub provider_session_id: String,
    pub transcript_path: String,
    pub parent: AdoptedSource,
    pub children: Vec<AdoptedSource>,
    pub server_identity: String,
    pub owner_generation: i64,
    pub parent_channel_id: String,
    pub channel_name: String,
    pub cwd: String,
}

impl ExternalAdoption {
    fn matches(&self, record: &HostedExecution) -> bool {
        record.state != HostedState::Pending
            && record.location.is_some()
            && record.expected.is_some()
            && self.owner_generation >= 0
            && filled(&[
                &self.provider_session_id,
                &self.transcript_path,
                &self.parent.prefix_hash,
                &self.server_identity,
                &self.parent_channel_id,
                &self.channel_name,
                &self.cwd,
            ])
            && self.parent.path == self.transcript_path
            && self.parent.session_id == self.provider_session_id
            && record.source_ref.initial_source.as_deref() == Some(self.transcript_path.as_str())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostedOwnership {
    #[default]
    Managed,
    ExternalOwned(Box<ExternalAdoption>),
}

impl HostedOwnership {
    fn is_managed(&self) -> bool {
        matches!(self, Self::Managed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostedExecution {
    #[serde(default, skip_serializing_if = "HostedOwnership::is_managed")]
    pub ownership: HostedOwnership,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<HostedLaunch>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub direct: bool,
    pub schema: u32,
    pub state: HostedState,
    pub execution_nonce: String,
    pub owner: HostedOwner,
    #[serde(deserialize_with = "present")]
    pub location: Option<HostedLocation>,
    #[serde(deserialize_with = "present")]
    pub expected: Option<ExpectedExecution>,
    pub source_ref: SourceRef,
}

fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(de: D) -> Result<Option<T>, D::Error> {
    Option::<T>::deserialize(de)
}

pub(super) fn filled(values: &[&str]) -> bool {
    values.iter().all(|value| !value.trim().is_empty())
}

impl HostedExecution {
    pub fn on_retired_host(&self) -> bool {
        self.external().is_none()
            && !self.direct
            && self.persisted_host() == RETIRED_HOST
            && self
                .launch
                .as_ref()
                .is_none_or(|launch| launch.host == RETIRED_HOST)
    }

    pub fn retired_without_evidence(&self) -> bool {
        self.state == HostedState::Retired
            && self.external().is_none()
            && self.expected.is_none()
            && self
                .location
                .as_ref()
                .is_none_or(|at| at.execution_node == self.owner.owner_node)
    }

    pub fn bound_as(&self, current: &Self) -> bool {
        if self.state != HostedState::Pending || current.state != HostedState::Bound {
            return false;
        }
        let mut bound = self.clone();
        bound.state = HostedState::Bound;
        bound == *current
    }

    pub fn holds_target(&self, target: &Value) -> bool {
        self.location.as_ref().is_some_and(|at| {
            target["host"] == at.host
                && target["owner"] == self.owner.logical_key
                && target["root"] == at.socket_addr
                && target["execution_nonce"] == self.execution_nonce
        })
    }

    pub fn pending(owner: HostedOwner, execution_nonce: String, source_ref: SourceRef) -> Self {
        Self {
            ownership: HostedOwnership::Managed,
            launch: None,
            direct: false,
            schema: HOSTED_EXECUTION_SCHEMA,
            state: HostedState::Pending,
            execution_nonce,
            owner,
            location: None,
            expected: None,
            source_ref,
        }
    }

    pub fn persisted_host(&self) -> &str {
        self.location
            .as_ref()
            .map(|at| at.host.as_str())
            .or_else(|| self.launch.as_ref().map(|launch| launch.host.as_str()))
            .unwrap_or(RETIRED_HOST)
    }

    pub fn external(&self) -> Option<&ExternalAdoption> {
        match &self.ownership {
            HostedOwnership::Managed => None,
            HostedOwnership::ExternalOwned(adoption) => Some(adoption),
        }
    }

    pub fn is_recorded(&self) -> bool {
        self.external().is_none() && self.source_ref.initial_source.is_some()
    }

    pub fn is_consistent(&self) -> bool {
        let owner = &self.owner;
        let source = &self.source_ref;
        let location_ok = self.location.as_ref().is_none_or(|l| {
            hosts_sessions(&l.host)
                && filled(&[&l.execution_node, &l.endpoint_config_key, &l.socket_addr])
                && filled(&[&l.named_session, &l.pane_id])
        });
        let launch_ok = self.launch.as_ref().is_none_or(|launch| {
            hosts_sessions(&launch.host)
                && filled(&[&launch.endpoint_config_key, &launch.socket_addr])
        });
        let expected_ok = self.expected.as_ref().is_none_or(|e| {
            e.binding_provider == owner.provider
                && e.binding_nonce == self.execution_nonce
                && e.root.pid > 0
                && e.provider_process.pid > 0
                && filled(&[&e.root.start, &e.provider_process.start, &e.provenance])
        });
        let bound_ok = self.state != HostedState::Bound
            || (self.location.is_some() != self.direct && self.expected.is_some());
        let direct_ok = !self.direct
            || (self.is_recorded() && self.location.is_none() && self.launch.is_none());
        self.schema == HOSTED_EXECUTION_SCHEMA
            && filled(&[
                &self.execution_nonce,
                &owner.provider,
                &owner.discord_token_hash,
            ])
            && filled(&[&owner.channel_id, &owner.logical_key, &owner.owner_node])
            && filled(&[&owner.runtime_root])
            && source.execution_nonce == self.execution_nonce
            && source.provider == owner.provider
            && source.channel == owner.channel_id
            && source.logical_key == owner.logical_key
            && source.runtime_root == owner.runtime_root
            && source
                .initial_source
                .as_deref()
                .is_none_or(|s| filled(&[s]))
            && location_ok
            && launch_ok
            && expected_ok
            && bound_ok
            && direct_ok
            && self
                .external()
                .is_none_or(|adoption| adoption.matches(self))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum HostedRecord {
    Legacy,
    Known(Box<HostedExecution>),
    Unknown(Value),
}

impl HostedRecord {
    pub fn decode(raw: Option<&Value>) -> Self {
        let Some(raw) = raw else {
            return Self::Legacy;
        };
        let Ok(mut record) = serde_json::from_value::<Box<HostedExecution>>(raw.clone()) else {
            return Self::Unknown(raw.clone());
        };
        if !raw.is_object() || !record.is_consistent() {
            return Self::Unknown(raw.clone());
        }
        if record.on_retired_host() {
            record.state = HostedState::Retired;
        }
        Self::Known(record)
    }

    pub(crate) fn deletable(&self) -> bool {
        match self {
            Self::Legacy => true,
            Self::Known(record) => {
                record.state == HostedState::Retired && record.external().is_none()
            }
            Self::Unknown(_) => false,
        }
    }
}
