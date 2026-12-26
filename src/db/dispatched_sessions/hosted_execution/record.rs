use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::config::session_hosts::ChannelEndpoint;
use crate::domain::host_observation::hosts_sessions;

pub const HOSTED_EXECUTION_SCHEMA: u32 = 1;
pub const HERDR_HOST: &str = "herdr";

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
    pub fn is_at(&self, endpoint: &ChannelEndpoint) -> bool {
        self.host == endpoint.host.as_str()
            && self.execution_node == endpoint.execution_node
            && self.endpoint_config_key == endpoint.key
            && self.socket_addr == endpoint.socket_path.to_string_lossy()
            && self.named_session == endpoint.herdr_session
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
    pub fn starts_ultra(&self) -> bool {
        self.effort.as_deref() == Some("ultra")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessStamp {
    pub pid: u32,
    pub start: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedExecution {
    pub binding_provider: String,
    pub binding_nonce: String,
    pub root: ProcessStamp,
    pub provider_process: ProcessStamp,
    pub provenance: String,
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

impl HostedExecution {
    pub fn adopted_by(&self, provider: &str, thread_id: &str, node: &str, generation: i64) -> bool {
        self.state == HostedState::Bound
            && self.is_consistent()
            && self.owner.provider == provider
            && self.owner.channel_id == thread_id
            && self
                .location
                .as_ref()
                .is_some_and(|location| location.execution_node == node)
            && self
                .external()
                .is_some_and(|adoption| adoption.owner_generation == generation)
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
            schema: HOSTED_EXECUTION_SCHEMA,
            state: HostedState::Pending,
            execution_nonce,
            owner,
            location: None,
            expected: None,
            source_ref,
        }
    }

    pub fn ended_on_another_host(&self, host: &str) -> bool {
        self.state == HostedState::Retired
            && self.location.as_ref().is_some_and(|at| at.host != host)
    }

    pub fn external(&self) -> Option<&ExternalAdoption> {
        match &self.ownership {
            HostedOwnership::Managed => None,
            HostedOwnership::ExternalOwned(adoption) => Some(adoption),
        }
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
        let relay_only = owner.provider == "antigravity" && source.initial_source.is_some();
        let bound_ok = self.state != HostedState::Bound
            || match (&self.location, &self.expected) {
                (Some(_), Some(_)) => true,
                (None, None) => relay_only,
                _ => false,
            };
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
        let known = raw
            .is_object()
            .then(|| serde_json::from_value::<Box<HostedExecution>>(raw.clone()).ok())
            .flatten()
            .filter(|record| record.is_consistent());
        known.map_or_else(|| Self::Unknown(raw.clone()), Self::Known)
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

#[cfg(test)]
mod tests {
    use super::super::test_support::{location, owner, record};
    use super::*;

    #[test]
    fn only_an_agy_relay_execution_is_bound_without_a_host_location() {
        let relay = |provider: &str, source: Option<&str>, placed: bool| {
            let owner = HostedOwner {
                provider: provider.into(),
                ..owner("833900001")
            };
            let mut bound = record(
                &owner,
                "0123456789abcdef0123456789abcdef",
                HostedState::Bound,
            );
            bound.source_ref.initial_source = source.map(str::to_owned);
            bound.expected = None;
            bound.location = placed.then(|| location("p_1"));
            HostedRecord::decode(Some(&serde_json::to_value(bound).unwrap()))
        };
        let journal = Some("3f1c9e1e-0000-4000-8000-000000000001:C:\\adk\\ar\\relay");
        assert!(matches!(
            relay("antigravity", journal, false),
            HostedRecord::Known(_)
        ));
        for refused in [
            relay("claude", journal, false),
            relay("codex", journal, false),
            relay("antigravity", None, false),
            relay("antigravity", journal, true),
        ] {
            assert!(matches!(refused, HostedRecord::Unknown(_)), "{refused:?}");
        }
    }
}
