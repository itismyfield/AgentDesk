use super::hosted::contract::ServerWitness;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, ProcessStamp,
};
use crate::services::session_host::{HostKindMarker, read_host_kind_marker};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedEndpointId {
    pub host: String,
    pub execution_node: String,
    pub endpoint_config_key: String,
    pub socket_addr: String,
    pub named_session: String,
}

impl HostedEndpointId {
    pub fn of(location: &HostedLocation) -> Self {
        Self {
            host: location.host.clone(),
            execution_node: location.execution_node.clone(),
            endpoint_config_key: location.endpoint_config_key.clone(),
            socket_addr: location.socket_addr.clone(),
            named_session: location.named_session.clone(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostedPaneEvidence {
    pub binding_nonce: Option<String>,
    pub root: Option<ProcessStamp>,
    pub provider_process: Option<ProcessStamp>,
    pub agent_session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostedPaneReading {
    Missing,
    Unreadable(String),
    Present(HostedPaneEvidence),
    ProviderExited(ProcessStamp),
}

pub trait HostedExecutionReader {
    fn endpoint(&self) -> Option<&HostedEndpointId>;
    fn read_pane(&self, pane_id: &str) -> HostedPaneReading;
    fn read_pane_with_peer(&self, pane_id: &str) -> (HostedPaneReading, Option<ServerWitness>) {
        (self.read_pane(pane_id), None)
    }
    fn reconnect_scope_matches(&self) -> bool {
        true
    }
    fn reconnect_scope_is_current(&self) -> bool {
        false
    }
}

pub struct NoHostedEndpoint;

impl HostedExecutionReader for NoHostedEndpoint {
    fn endpoint(&self) -> Option<&HostedEndpointId> {
        None
    }

    fn read_pane(&self, _pane_id: &str) -> HostedPaneReading {
        HostedPaneReading::Unreadable("no hosted endpoint".to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostedMarkerEvidence {
    Recorded,
    OtherHost,
    Lost,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedCurrentExecution {
    pub location: HostedLocation,
    pub binding_nonce: Option<String>,
    pub root: Option<ProcessStamp>,
    pub provider_process: Option<ProcessStamp>,
    pub marker: HostedMarkerEvidence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostedUnknown {
    NoStoredEvidence,
    EndpointChanged,
    MarkerLost,
    NotObserved,
    ProbeFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostedMismatch {
    OtherPane,
    OtherHostMarker,
    OtherNonce,
    RootReplaced,
    ProviderReplaced,
    ProviderExited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostedExecutionMatch {
    Match,
    Mismatch(HostedMismatch),
    Unknown(HostedUnknown),
}

fn stamp(stored: &ProcessStamp, current: Option<&ProcessStamp>) -> Option<bool> {
    current.map(|current| current == stored)
}

pub fn compare_hosted_execution(
    stored: &HostedExecution,
    current: &HostedCurrentExecution,
) -> HostedExecutionMatch {
    use HostedExecutionMatch::{Match, Mismatch, Unknown};
    let (Some(location), Some(expected)) = (&stored.location, &stored.expected) else {
        return Unknown(HostedUnknown::NoStoredEvidence);
    };
    let now = &current.location;
    let same_endpoint = (&location.host, &location.execution_node)
        == (&now.host, &now.execution_node)
        && (&location.endpoint_config_key, &location.socket_addr)
            == (&now.endpoint_config_key, &now.socket_addr)
        && location.named_session == now.named_session;
    if !same_endpoint {
        return Unknown(HostedUnknown::EndpointChanged);
    }
    if location.pane_id != now.pane_id {
        return Mismatch(HostedMismatch::OtherPane);
    }
    if current.marker == HostedMarkerEvidence::OtherHost {
        return Mismatch(HostedMismatch::OtherHostMarker);
    }
    let checks = [
        (
            current
                .binding_nonce
                .as_deref()
                .map(|nonce| nonce == stored.execution_nonce),
            HostedMismatch::OtherNonce,
        ),
        (
            stamp(&expected.root, current.root.as_ref()),
            HostedMismatch::RootReplaced,
        ),
        (
            stamp(
                &expected.provider_process,
                current.provider_process.as_ref(),
            ),
            HostedMismatch::ProviderReplaced,
        ),
    ];
    let trusted = |kind: &HostedMismatch| {
        current.marker == HostedMarkerEvidence::Recorded || *kind != HostedMismatch::OtherNonce
    };
    let replaced = checks
        .iter()
        .find(|(same, kind)| *same == Some(false) && trusted(kind));
    if let Some((_, mismatch)) = replaced {
        return Mismatch(*mismatch);
    }
    if current.marker == HostedMarkerEvidence::Lost {
        return Unknown(HostedUnknown::MarkerLost);
    }
    if checks.iter().any(|(same, _)| same.is_none()) {
        return Unknown(HostedUnknown::NotObserved);
    }
    Match
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostRecovery {
    SameExecution,
    Gone,
    Withheld(HostedMismatch),
    Unknown(HostedUnknown),
}

#[cfg(any(test, feature = "test-support"))]
thread_local! { static IN_PORT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

#[cfg(any(test, feature = "test-support"))]
pub fn recover_in_effect() -> bool {
    IN_PORT.get()
}

pub fn recover(record: &HostedExecution, witness: &dyn HostedExecutionReader) -> HostRecovery {
    #[cfg(any(test, feature = "test-support"))]
    let entered = IN_PORT.replace(true);
    let recovery = read_stored(record, witness);
    #[cfg(any(test, feature = "test-support"))]
    IN_PORT.set(entered);
    tracing::debug!(?recovery, "host recover read");
    recovery
}

fn read_stored(record: &HostedExecution, witness: &dyn HostedExecutionReader) -> HostRecovery {
    use HostedUnknown::{EndpointChanged, NoStoredEvidence, ProbeFailed};
    let (Some(stored), Some(_)) = (&record.location, &record.expected) else {
        return HostRecovery::Unknown(NoStoredEvidence);
    };
    match witness.endpoint() {
        None => return HostRecovery::Unknown(ProbeFailed),
        Some(endpoint) if *endpoint != HostedEndpointId::of(stored) => {
            return HostRecovery::Unknown(EndpointChanged);
        }
        Some(_) => {}
    }
    let (evidence, exited) = match witness.read_pane(&stored.pane_id) {
        HostedPaneReading::Missing => return HostRecovery::Gone,
        HostedPaneReading::Unreadable(_) => return HostRecovery::Unknown(ProbeFailed),
        HostedPaneReading::Present(evidence) => (evidence, false),
        HostedPaneReading::ProviderExited(root) => (
            HostedPaneEvidence {
                root: Some(root),
                ..Default::default()
            },
            true,
        ),
    };
    let current = HostedCurrentExecution {
        location: stored.clone(),
        binding_nonce: evidence.binding_nonce,
        root: evidence.root,
        provider_process: evidence.provider_process,
        marker: marker_evidence(&record.owner.logical_key, &stored.host),
    };
    match compare_hosted_execution(record, &current) {
        HostedExecutionMatch::Match => HostRecovery::SameExecution,
        HostedExecutionMatch::Mismatch(why) => HostRecovery::Withheld(why),
        HostedExecutionMatch::Unknown(HostedUnknown::NotObserved) if exited => {
            HostRecovery::Withheld(HostedMismatch::ProviderExited)
        }
        HostedExecutionMatch::Unknown(why) => HostRecovery::Unknown(why),
    }
}

fn marker_evidence(logical_key: &str, host: &str) -> HostedMarkerEvidence {
    match read_host_kind_marker(logical_key) {
        HostKindMarker::Known(kind) if kind.as_str() == host => HostedMarkerEvidence::Recorded,
        HostKindMarker::Known(_) => HostedMarkerEvidence::OtherHost,
        _ => HostedMarkerEvidence::Lost,
    }
}
