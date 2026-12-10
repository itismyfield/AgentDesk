//! This node's Herdr endpoints from the boot `session_hosts` section: socket transports, the
//! read-only `host_for(Herdr)` host, the launch host and gated targets. Building dials nothing.
#![cfg_attr(not(test), allow(dead_code))]

use std::path::PathBuf;
use std::sync::Arc;
#[cfg(not(test))]
use std::sync::OnceLock;

use super::herdr::contract::{HerdrOutcome, HerdrTransport, ServerHello, ServerWitness, Witnessed};
#[cfg(unix)]
use super::herdr::launch_host::SocketHerdrLaunchHost;
use super::herdr::model::{HerdrCall, HerdrEndpoint};
use super::herdr::observe::RestoreUnverified;
use super::herdr::policy::permit::ExistingMutationEvidence;
use super::herdr_gate::{HerdrPaneView, HerdrTarget, PaneProvider, PaneReading};
use super::herdr_host::{HerdrHost, UnconfiguredHerdrHost};
use super::model::{
    HostCapabilities, HostError, HostKind, HostLiveness, HostMutation, HostPresence, HostRefusal,
    HostSessionRef,
};
use super::traits::InteractiveSessionHost;
use crate::config::session_hosts::BootSessionHosts;
use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, HostedState};

/// One socket transport shared by an endpoint's host and its input targets, so their
/// mutations stay one at a time.
#[derive(Clone)]
struct Shared {
    transport: Arc<dyn HerdrTransport>,
    witness: Option<ServerWitness>,
}

impl Shared {
    fn new(transport: Arc<dyn HerdrTransport>) -> Self {
        Self {
            transport,
            witness: None,
        }
    }
}

impl HerdrTransport for Shared {
    fn call(&self, call: &HerdrCall) -> (HerdrOutcome, Witnessed) {
        if let Some(witness) = &self.witness {
            let outcome = self.transport.call_with_witness(call, witness);
            let answered = outcome
                .as_ref()
                .map(|_| witness.clone())
                .map_err(|_| RestoreUnverified::NoPeer);
            return (outcome, answered);
        }
        self.transport.call(call)
    }

    fn call_with_witness(&self, call: &HerdrCall, expected: &ServerWitness) -> HerdrOutcome {
        self.transport.call_with_witness(call, expected)
    }

    fn hello(&self) -> Result<ServerHello, RestoreUnverified> {
        self.transport.hello()
    }

    fn server_witness(&self) -> Witnessed {
        self.witness
            .clone()
            .map_or_else(|| self.transport.server_witness(), Ok)
    }
}

/// The endpoint host for reads only: input reaches a pane through its `HerdrTarget` gate.
pub(crate) struct ReadOnlyHerdrHost(HerdrHost<Shared>);

const INPUT_GATED: &str = "herdr_input_goes_through_its_mutation_gate";

fn gated() -> Result<HostMutation, HostError> {
    Ok(HostMutation::Refused(HostRefusal::Precondition(
        INPUT_GATED.to_string(),
    )))
}

impl InteractiveSessionHost for ReadOnlyHerdrHost {
    fn kind(&self) -> HostKind {
        self.0.kind()
    }

    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities {
            send_text: false,
            send_keys: false,
            interrupt: false,
            ..self.0.capabilities()
        }
    }

    fn presence(&self, session: HostSessionRef<'_>) -> HostPresence {
        self.0.presence(session)
    }

    fn liveness(&self, session: HostSessionRef<'_>) -> HostLiveness {
        self.0.liveness(session)
    }

    fn send_text(&self, _: HostSessionRef<'_>, _: &str) -> Result<HostMutation, HostError> {
        gated()
    }

    fn send_keys(&self, _: HostSessionRef<'_>, _: &[&str]) -> Result<HostMutation, HostError> {
        gated()
    }

    fn interrupt(&self, _: HostSessionRef<'_>) -> Result<HostMutation, HostError> {
        gated()
    }

    fn capture_screen(
        &self,
        session: HostSessionRef<'_>,
        scroll_back: i32,
    ) -> Result<String, HostError> {
        self.0.capture_screen(session, scroll_back)
    }

    fn current_working_dir(
        &self,
        session: HostSessionRef<'_>,
    ) -> Result<Option<PathBuf>, HostError> {
        self.0.current_working_dir(session)
    }

    fn execution_pid(&self, session: HostSessionRef<'_>) -> Result<Option<u32>, HostError> {
        self.0.execution_pid(session)
    }

    #[cfg(unix)]
    fn verify_stale_turn_execution(&self, target: &HerdrTarget) -> bool {
        target.execution_alive()
    }
}

struct Registered {
    endpoint: HerdrEndpoint,
    transport: Shared,
    host: ReadOnlyHerdrHost,
}

#[cfg(any(test, feature = "test-support"))]
type TestReads = (
    fn(&dyn HerdrTransport, &HerdrEndpoint) -> super::herdr::observe::RestoreResume,
    Arc<dyn super::herdr::pane_probe::ProcessOs>,
);

pub struct HerdrRegistry {
    endpoints: Vec<Registered>,
    #[cfg(unix)]
    launch: Option<SocketHerdrLaunchHost>,
    /// E7 and process reads every target gets instead of the OS ones.
    #[cfg(any(test, feature = "test-support"))]
    reads: Option<TestReads>,
}

impl HerdrRegistry {
    const EMPTY: Self = Self {
        endpoints: Vec::new(),
        #[cfg(unix)]
        launch: None,
        #[cfg(any(test, feature = "test-support"))]
        reads: None,
    };

    /// The endpoints whose `execution_node` is this node. No socket is dialled here.
    pub fn build(boot: &BootSessionHosts) -> Self {
        let Some(local) = boot.local_node() else {
            return Self::EMPTY;
        };
        let endpoints: Vec<HerdrEndpoint> = boot
            .config()
            .herdr
            .endpoints
            .iter()
            .filter(|(_, configured)| configured.execution_node.trim() == local)
            .filter_map(|(key, configured)| {
                HerdrEndpoint::new(
                    local,
                    key,
                    &configured.socket_path,
                    &configured.herdr_session,
                )
                .and_then(|endpoint| match configured.mode {
                    crate::config::session_hosts::EndpointMode::LegacyDedicated => {
                        endpoint.with_herdr_home(&configured.herdr_home)
                    }
                    crate::config::session_hosts::EndpointMode::UserDefault => Ok(endpoint),
                })
                .map(|endpoint| endpoint.with_mode(configured.mode))
                .ok()
            })
            .collect();
        Self::over(endpoints)
    }

    #[cfg(unix)]
    fn over(endpoints: Vec<HerdrEndpoint>) -> Self {
        use super::herdr::transport::{HerdrSocketConfig, HerdrSocketTransport};
        use super::herdr::wire::LineJsonFraming;
        if endpoints.is_empty() {
            return Self::EMPTY;
        }
        let config = HerdrSocketConfig::default();
        let launch = SocketHerdrLaunchHost::new(endpoints.clone(), config);
        let endpoints = endpoints
            .into_iter()
            .map(|endpoint| {
                let socket = HerdrSocketTransport::new(&endpoint, config, LineJsonFraming);
                let transport = Shared::new(Arc::new(socket));
                Registered::new(endpoint, transport)
            })
            .collect();
        Self {
            endpoints,
            launch: Some(launch),
            #[cfg(any(test, feature = "test-support"))]
            reads: None,
        }
    }

    /// No Herdr transport exists off Unix, so no endpoint registers there.
    #[cfg(not(unix))]
    fn over(_endpoints: Vec<HerdrEndpoint>) -> Self {
        Self::EMPTY
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_transport(endpoint: HerdrEndpoint, transport: Arc<dyn HerdrTransport>) -> Self {
        Self {
            endpoints: vec![Registered::new(endpoint, Shared::new(transport))],
            ..Self::EMPTY
        }
    }

    #[cfg(all(any(test, feature = "test-support"), unix))]
    pub fn with_launch_host(mut self, host: SocketHerdrLaunchHost) -> Self {
        self.launch = Some(host);
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_reads(self, reads: TestReads) -> Self {
        Self {
            reads: Some(reads),
            ..self
        }
    }

    pub fn is_empty(&self) -> bool {
        self.endpoints.is_empty()
    }

    /// Reads whole registered endpoints. A changed server or exceeded budget is not a census.
    pub fn read_pane_census(&self, limit: usize) -> Result<Vec<(String, Vec<String>)>, String> {
        use super::herdr::model::{HERDR_PROTOCOL, HerdrRequest, HerdrResult};
        let mut census = Vec::new();
        let mut count = self.endpoints.len();
        for registered in &self.endpoints {
            if count > limit {
                return Err("Herdr census budget exceeded".into());
            }
            let before = registered
                .transport
                .server_witness()
                .map_err(|e| format!("{e:?}"))?;
            if before.socket != registered.endpoint.socket_path() {
                return Err("Herdr census socket witness mismatch".into());
            }
            let call = HerdrCall {
                id: uuid::Uuid::new_v4().to_string(),
                request: HerdrRequest::SessionSnapshot {},
            };
            let (outcome, answered) = registered.transport.call(&call);
            if answered.as_ref() != Ok(&before)
                || registered.transport.server_witness().as_ref() != Ok(&before)
            {
                return Err("Herdr census server changed".into());
            }
            let reply = outcome.map_err(|e| format!("{e:?}"))?;
            if reply.id != call.id {
                return Err("Herdr census reply mismatch".into());
            }
            let HerdrResult::SessionSnapshot { snapshot } =
                reply.body.map_err(|e| format!("{e:?}"))?
            else {
                return Err("Herdr census snapshot unavailable".into());
            };
            if snapshot.protocol != HERDR_PROTOCOL {
                return Err("Herdr census protocol mismatch".into());
            }
            count = count.saturating_add(snapshot.panes.len());
            let mut panes: Vec<_> = snapshot
                .panes
                .into_iter()
                .map(|pane| pane.pane_id)
                .collect();
            panes.sort();
            if panes.iter().any(|pane| pane.is_empty())
                || panes.windows(2).any(|pair| pair[0] == pair[1])
            {
                return Err("Herdr census invalid pane identity".into());
            }
            if count > limit {
                return Err("Herdr census budget exceeded".into());
            }
            census.push((
                format!("{}:{before:?}", registered.endpoint.config_key()),
                panes,
            ));
        }
        census.sort();
        Ok(census)
    }

    /// Reads cwd only on the endpoint named by this execution, never another endpoint's pane.
    pub fn working_dir(&self, stored: &HostedExecution) -> Option<PathBuf> {
        let entry = self.endpoints.iter().find(|entry| {
            HerdrPaneView::new(&entry.endpoint, Arc::new(entry.transport.clone()), stored).is_some()
        })?;
        let pane = &stored.location.as_ref()?.pane_id;
        let reference = HostSessionRef::herdr_pane(pane);
        entry.host.current_working_dir(reference).ok().flatten()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn sole_host_for_test(&self) -> Option<&dyn InteractiveSessionHost> {
        self.sole_host()
    }

    /// The one local endpoint's read-only host; none, or several, give no host.
    pub(crate) fn sole_host(&self) -> Option<&dyn InteractiveSessionHost> {
        match self.endpoints.as_slice() {
            [only] => Some(&only.host),
            _ => None,
        }
    }

    pub fn idle_cleanup_support(
        &self,
        stored: Option<&HostedExecution>,
    ) -> Result<(), &'static str> {
        stored
            .and_then(|stored| self.host_for_execution(stored))
            .map(|host| host as &dyn InteractiveSessionHost)
            .unwrap_or(&UnconfiguredHerdrHost)
            .idle_cleanup_support()
    }

    #[cfg(unix)]
    pub(crate) fn sweep_idle_channel(
        &self,
        stored: &HostedExecution,
        current: &[(String, String)],
        dispatch_in_flight: bool,
        idle_for: std::time::Duration,
    ) {
        use crate::services::herdr_launch::{HerdrLaunchEndpoint, HerdrLaunchHost};

        let (Some(location), Some(launch)) = (&stored.location, &self.launch) else {
            return;
        };
        let Some(host) = self.host_for_execution(stored) else {
            return;
        };
        let endpoint = HerdrLaunchEndpoint {
            execution_node: location.execution_node.clone(),
            config_key: location.endpoint_config_key.clone(),
            socket_addr: location.socket_addr.clone(),
            herdr_session: location.named_session.clone(),
        };
        let Ok(witness) = launch.unplaced_witness(&endpoint, &stored.execution_nonce) else {
            return;
        };
        host.0.sweep_idle_workspaces(&super::IdleWorkspaceSweep {
            logical_key: &stored.owner.logical_key,
            current,
            dispatch_in_flight,
            idle_for,
            witness: &witness,
        });
    }

    fn host_for_execution(&self, stored: &HostedExecution) -> Option<&ReadOnlyHerdrHost> {
        self.endpoint_for_execution(stored).map(|entry| &entry.host)
    }

    fn endpoint_for_execution(&self, stored: &HostedExecution) -> Option<&Registered> {
        let location = stored.location.as_ref()?;
        self.endpoints
            .iter()
            .find(|entry| super::herdr_gate::on_endpoint(location, &entry.endpoint))
    }

    #[cfg(unix)]
    pub fn stale_turn_target_matches(
        &self,
        stored: &HostedExecution,
        locator: Option<&super::model::HostedRuntimeLocator>,
    ) -> bool {
        use crate::services::tmux_common::host_marker::{HostKindMarker, read_host_kind_marker};
        let Some((host, location)) = self
            .host_for_execution(stored)
            .zip(stored.location.as_ref())
        else {
            return false;
        };
        read_host_kind_marker(&stored.owner.logical_key) == HostKindMarker::Known(host.kind())
            && locator.is_none_or(|locator| {
                locator.host_kind == host.kind()
                    && locator.host_session_id == location.named_session
                    && locator.pane.as_deref() == Some(location.pane_id.as_str())
                    && locator
                        .execution_node
                        .as_ref()
                        .is_none_or(|node| node == &location.execution_node)
            })
    }

    #[cfg(unix)]
    pub fn verify_stale_turn_execution(&self, stored: &HostedExecution) -> bool {
        if !self.stale_turn_target_matches(stored, None) {
            return false;
        }
        let host = self.host_for_execution(stored);
        let target = self.target_with_evidence(stored, ExistingMutationEvidence::default());
        host.zip(target)
            .is_some_and(|(host, target)| host.verify_stale_turn_execution(&target))
    }

    /// Read the stored pane through the registered endpoint that owns its location.
    pub(super) fn execution_presence(&self, stored: &HostedExecution) -> Option<HostPresence> {
        let location = stored.location.as_ref()?;
        let host = self.host_for_execution(stored)?;
        Some(host.presence(HostSessionRef::herdr_pane(&location.pane_id)))
    }

    /// Capture only while the registered server and the original pane processes still agree.
    pub fn capture_execution(
        &self,
        stored: &HostedExecution,
        scroll_back: i32,
    ) -> Option<(&'static str, Result<String, HostError>)> {
        if stored.state != HostedState::Bound {
            return None;
        }
        let expected = stored.expected.as_ref()?;
        let entry = self.endpoint_for_execution(stored)?;
        let mut transport = entry.transport.clone();
        transport.witness = Some(transport.server_witness().ok()?);
        let view = self.view_on(stored, &entry.endpoint, transport.clone())?;
        let matches_execution = || {
            matches!(view.read_execution(), PaneReading::Present {
            root, provider: PaneProvider::Execution(provider),
        } if root == expected.root && provider == expected.provider_process)
        };
        if !matches_execution() {
            return None;
        }

        let host = ReadOnlyHerdrHost(HerdrHost::new(entry.endpoint.clone(), transport));
        let screen = host.capture_screen(HostSessionRef::herdr_pane(view.pane_id()), scroll_back);
        if screen.is_ok() && !matches_execution() {
            return None;
        }
        Some((host.kind().as_str(), screen))
    }

    #[cfg(unix)]
    pub fn launch_host(&self) -> Option<&SocketHerdrLaunchHost> {
        self.launch.as_ref()
    }

    /// The gated input target of a stored execution located on a registered endpoint.
    pub fn target(&self, stored: &HostedExecution) -> Option<HerdrTarget> {
        self.target_with_evidence_result(stored, self.existing_mutation_evidence(stored))
    }

    fn existing_mutation_evidence(
        &self,
        stored: &HostedExecution,
    ) -> Result<ExistingMutationEvidence, super::herdr::policy::Unverified> {
        #[cfg(unix)]
        if let Some(location) = &stored.location {
            return self
                .endpoints
                .iter()
                .find(|r| {
                    r.endpoint.config_key() == location.endpoint_config_key
                        && r.endpoint.execution_node() == location.execution_node
                })
                .filter(|r| {
                    r.endpoint.mode() == crate::config::session_hosts::EndpointMode::UserDefault
                })
                .and_then(|r| {
                    self.launch.as_ref().map(|launch| {
                        launch.mutation_evidence(&r.endpoint, &stored.execution_nonce)
                    })
                })
                .unwrap_or_else(|| Ok(ExistingMutationEvidence::default()));
        }
        #[cfg(not(unix))]
        let _ = stored;
        Ok(ExistingMutationEvidence::default())
    }

    #[cfg(unix)]
    pub fn placed_pending_target(
        &self,
        stored: &HostedExecution,
    ) -> Option<super::herdr_gate::placed_pending::PlacedPendingTarget> {
        use super::herdr_gate::{on_endpoint, placed_pending::PlacedPendingTarget};
        let location = stored.location.as_ref()?;
        let registered = self
            .endpoints
            .iter()
            .find(|entry| on_endpoint(location, &entry.endpoint))?;
        let target = PlacedPendingTarget::new(
            registered.endpoint.clone(),
            Arc::new(registered.transport.clone()),
            stored,
            self.existing_mutation_evidence(stored),
        )?;
        #[cfg(any(test, feature = "test-support"))]
        if let Some((restore, os)) = &self.reads {
            return Some(target.with_reads(*restore, os.clone()));
        }
        Some(target)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn target_with_evidence_for_test(
        &self,
        stored: &HostedExecution,
        evidence: ExistingMutationEvidence,
    ) -> Option<HerdrTarget> {
        self.target_with_evidence(stored, evidence)
    }

    /// Preloaded evidence only; constructing or judging a target performs no store lookup.
    pub fn target_with_evidence(
        &self,
        stored: &HostedExecution,
        evidence: ExistingMutationEvidence,
    ) -> Option<HerdrTarget> {
        self.target_with_evidence_result(stored, Ok(evidence))
    }

    pub(crate) fn target_with_evidence_result(
        &self,
        stored: &HostedExecution,
        evidence: Result<ExistingMutationEvidence, super::herdr::policy::Unverified>,
    ) -> Option<HerdrTarget> {
        let target = self.endpoints.iter().find_map(|registered| {
            let transport: Arc<dyn HerdrTransport> = Arc::new(registered.transport.clone());
            HerdrTarget::new_with_evidence_result(
                registered.endpoint.clone(),
                transport,
                stored,
                evidence.clone(),
            )
        });
        #[cfg(any(test, feature = "test-support"))]
        let target = match &self.reads {
            Some((restore, os)) => target.map(|target| target.with_reads(*restore, os.clone())),
            None => target,
        };
        target
    }

    /// A read-only view of a stored execution located on a registered endpoint; unlike a target
    /// it needs no launch evidence.
    pub fn view(&self, stored: &HostedExecution) -> Option<HerdrPaneView> {
        let entry = self.endpoint_for_execution(stored)?;
        self.view_on(stored, &entry.endpoint, entry.transport.clone())
    }

    fn view_on(
        &self,
        stored: &HostedExecution,
        endpoint: &HerdrEndpoint,
        transport: Shared,
    ) -> Option<HerdrPaneView> {
        let view = HerdrPaneView::new(endpoint, Arc::new(transport), stored);
        #[cfg(any(test, feature = "test-support"))]
        let view = match &self.reads {
            Some((_, os)) => view.map(|view| view.with_os(os.clone())),
            None => view,
        };
        view
    }

    #[cfg(unix)]
    pub fn retired_probe(
        &self,
        stored: &HostedExecution,
    ) -> Option<super::herdr_gate::legacy_return::RetiredProbe> {
        use super::herdr_gate::legacy_return::RetiredProbe;
        let probe = self.endpoints.iter().find_map(|registered| {
            let transport: Arc<dyn HerdrTransport> = Arc::new(registered.transport.clone());
            RetiredProbe::new(registered.endpoint.clone(), transport, stored)
        });
        #[cfg(any(test, feature = "test-support"))]
        let probe = match &self.reads {
            Some((_, os)) => probe.map(|probe| probe.with_os(os.clone())),
            None => probe,
        };
        probe
    }
}

impl Registered {
    fn new(endpoint: HerdrEndpoint, transport: Shared) -> Self {
        let host = ReadOnlyHerdrHost(HerdrHost::new(endpoint.clone(), transport.clone()));
        Self {
            endpoint,
            transport,
            host,
        }
    }
}

static EMPTY: HerdrRegistry = HerdrRegistry::EMPTY;
#[cfg(not(any(test, feature = "test-support")))]
static REGISTRY: OnceLock<HerdrRegistry> = OnceLock::new();

/// The registry of the boot section, fixed on first use after boot installed it.
#[cfg(not(any(test, feature = "test-support")))]
pub fn registry() -> &'static HerdrRegistry {
    if let Some(registry) = REGISTRY.get() {
        return registry;
    }
    crate::config::session_hosts::with_boot(|boot| match boot {
        Some(boot) => REGISTRY.get_or_init(|| HerdrRegistry::build(boot)),
        None => &EMPTY,
    })
}

/// Tests see only a registry they installed on their own thread.
#[cfg(any(test, feature = "test-support"))]
pub fn registry() -> &'static HerdrRegistry {
    FORCED.with(|forced| forced.get()).unwrap_or(&EMPTY)
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static FORCED: std::cell::Cell<Option<&'static HerdrRegistry>> = const { std::cell::Cell::new(None) };
}

/// Installs `registry` on this thread until dropped.
#[cfg(any(test, feature = "test-support"))]
pub struct ForcedRegistry(Option<&'static HerdrRegistry>);

#[cfg(any(test, feature = "test-support"))]
pub fn force_for_test(registry: HerdrRegistry) -> ForcedRegistry {
    let leaked: &'static HerdrRegistry = Box::leak(Box::new(registry));
    ForcedRegistry(FORCED.with(|forced| forced.replace(Some(leaked))))
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for ForcedRegistry {
    fn drop(&mut self) {
        FORCED.with(|forced| forced.set(self.0.take()));
    }
}

#[cfg(all(test, unix))]
#[path = "herdr_registry_census_tests.rs"]
mod census_tests;
