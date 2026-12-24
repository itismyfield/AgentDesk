#![cfg_attr(not(test), allow(dead_code))]

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use super::adopted::AdoptedPane;
use super::herdr::contract::{
    HerdrOutcome, HerdrTransport, ServerHello, ServerWitness, Witnessed, WriteAdmission,
};
#[cfg(unix)]
use super::herdr::launch_host::SocketHerdrLaunchHost;
use super::herdr::model::{HerdrCall, HerdrEndpoint};
use super::herdr::observe::RestoreUnverified;
use super::herdr::policy::permit::ExistingMutationEvidence;
use super::herdr_gate::{HerdrPaneView, HerdrTarget, PaneProvider, PaneReading};
use super::herdr_host::HerdrHost;
use super::model::{HostError, HostPresence, HostSessionRef};
use super::traits::{Captured, InteractiveSessionHost, RecordedExecution};
use crate::config::session_hosts::BootSessionHosts;
use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, HostedState};

/// One socket transport shared by an endpoint's host and its input targets, so their
/// mutations stay one at a time.
#[derive(Clone)]
pub(super) struct Shared {
    transport: Arc<dyn HerdrTransport>,
    witness: Option<ServerWitness>,
}

impl Shared {
    pub(super) fn new(transport: Arc<dyn HerdrTransport>) -> Self {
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

    fn call_with_admission(
        &self,
        call: &HerdrCall,
        expected: &ServerWitness,
        admission: Option<&WriteAdmission>,
    ) -> HerdrOutcome {
        self.transport
            .call_with_admission(call, expected, admission)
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

pub(super) struct Registered {
    pub(super) endpoint: HerdrEndpoint,
    pub(super) transport: Shared,
    host: HerdrHost<Shared>,
}

#[cfg(any(test, feature = "test-support"))]
type TestReads = (
    Result<ServerWitness, super::herdr::policy::Unverified>,
    Arc<dyn super::herdr::pane_probe::ProcessOs>,
);

pub fn adopted_pane(record: &HostedExecution) -> Option<Arc<dyn AdoptedPane>> {
    let target = recorded_target(record)?;
    Some(Arc::new(target))
}

pub(super) fn recorded_target(record: &HostedExecution) -> Option<HerdrTarget> {
    registry().target(record)
}

#[cfg(unix)]
pub(super) fn recorded_view(record: &HostedExecution) -> Option<HerdrPaneView> {
    registry().view(record)
}

pub(super) fn serves_herdr() -> bool {
    !registry().is_empty()
}

pub(super) struct HerdrExecution {
    registry: &'static HerdrRegistry,
    record: HostedExecution,
}

impl HerdrExecution {
    pub(super) fn of(record: &HostedExecution) -> Self {
        Self {
            registry: registry(),
            record: record.clone(),
        }
    }
}

impl RecordedExecution for HerdrExecution {
    #[cfg(unix)]
    fn retired_ended(&self) -> bool {
        let probe = self.registry.retired_probe(&self.record);
        let proof = probe.and_then(|probe| probe.observe().ok());
        proof.is_some_and(|proof| proof.matches(&self.record))
    }

    fn working_dir(&self) -> Option<PathBuf> {
        self.registry.working_dir(&self.record)
    }

    fn presence(&self) -> Option<HostPresence> {
        self.registry.execution_presence(&self.record)
    }

    fn kept_dir(&self) -> Option<Option<PathBuf>> {
        self.registry.view(&self.record).map(|_| None)
    }

    #[cfg(unix)]
    fn keeps_turn_target(&self) -> bool {
        self.registry.stale_turn_target_matches(&self.record, None)
    }

    fn capture(&self, history_lines: u32) -> Option<Captured> {
        self.registry.capture_execution(&self.record, history_lines)
    }
}

pub struct HerdrRegistry {
    pub(super) endpoints: Vec<Registered>,
    #[cfg(unix)]
    launch: Option<SocketHerdrLaunchHost>,
    #[cfg(any(test, feature = "test-support"))]
    pub(super) reads: Option<TestReads>,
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

    #[cfg(all(any(test, feature = "test-support"), unix))]
    pub fn with_own_process_policy_for_test(mut self) -> Self {
        self.launch = self
            .launch
            .map(SocketHerdrLaunchHost::with_own_process_policy_for_test);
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
        let mut census = Vec::new();
        self.visit_panes(limit, |registered, before, panes| {
            census.push((
                format!("{}:{before:?}", registered.endpoint.config_key()),
                panes,
            ));
            Ok(())
        })?;
        census.sort();
        Ok(census)
    }

    pub fn live_working_dirs(&self) -> Result<Vec<PathBuf>, String> {
        let mut paths = Vec::new();
        self.visit_panes(65_536, |registered, witness, panes| {
            let mut transport = registered.transport.clone();
            transport.witness = Some(witness.clone());
            let host = HerdrHost::new(registered.endpoint.clone(), transport);
            for pane in panes {
                let path = host
                    .current_working_dir(HostSessionRef::herdr_pane(&pane))
                    .map_err(|_| "Herdr pane cwd probe failed")?
                    .ok_or("Herdr pane cwd missing")?;
                paths.push(path);
            }
            Ok(())
        })?;
        Ok(paths)
    }

    fn visit_panes(
        &self,
        limit: usize,
        mut visit: impl FnMut(&Registered, &ServerWitness, Vec<String>) -> Result<(), String>,
    ) -> Result<(), String> {
        use super::herdr::model::{HERDR_PROTOCOL, HerdrRequest, HerdrResult};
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
            if answered.as_ref() != Ok(&before) {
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
            visit(registered, &before, panes)?;
            if registered.transport.server_witness().as_ref() != Ok(&before) {
                return Err("Herdr census server changed".into());
            }
        }
        Ok(())
    }

    /// Reads cwd only on the endpoint named by this execution, never another endpoint's pane.
    pub fn working_dir(&self, stored: &HostedExecution) -> Option<PathBuf> {
        let (_, cwd) = self.read_execution(stored, InteractiveSessionHost::current_working_dir)?;
        cwd.ok().flatten()
    }

    pub(super) fn idle_cleanup_support(
        &self,
        stored: Option<&HostedExecution>,
    ) -> Result<(), &'static str> {
        stored
            .filter(|record| {
                record.state == HostedState::Bound
                    && record.expected.is_some()
                    && record
                        .location
                        .as_ref()
                        .is_some_and(|location| location.execution_node == record.owner.owner_node)
            })
            .and_then(|stored| self.host_for_execution(stored))
            .filter(|_| cfg!(unix))
            .map(|_| ())
            .ok_or("herdr_idle_cleanup_requires_core")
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
        host.sweep_idle_workspaces(&super::IdleWorkspaceSweep {
            logical_key: &stored.owner.logical_key,
            current,
            dispatch_in_flight,
            idle_for,
            witness: &witness,
        });
    }

    fn host_for_execution(&self, stored: &HostedExecution) -> Option<&HerdrHost<Shared>> {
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
        use crate::services::session_host::{HostKindMarker, read_host_kind_marker};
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

    /// Read the stored pane through the registered endpoint that owns its location.
    pub fn execution_presence(&self, stored: &HostedExecution) -> Option<HostPresence> {
        let location = stored.location.as_ref()?;
        let host = self.host_for_execution(stored)?;
        Some(host.presence(HostSessionRef::herdr_pane(&location.pane_id)))
    }

    /// Capture only while the registered server and the original pane processes still agree.
    pub fn capture_execution(
        &self,
        stored: &HostedExecution,
        history_lines: u32,
    ) -> Option<(&'static str, Result<String, HostError>)> {
        self.read_execution(stored, |host, pane| {
            host.capture_screen(pane, history_lines)
        })
    }

    fn read_execution<T>(
        &self,
        stored: &HostedExecution,
        read: impl FnOnce(&HerdrHost<Shared>, HostSessionRef<'_>) -> Result<T, HostError>,
    ) -> Option<(&'static str, Result<T, HostError>)> {
        if stored.state != HostedState::Bound {
            return None;
        }
        let expected = stored.expected.as_ref()?;
        let entry = self.endpoint_for_execution(stored)?;
        let mut transport = entry.transport.clone();
        transport.witness = Some(transport.server_witness().ok()?);
        let view = self.view_on(stored, &entry.endpoint, transport.clone())?;
        let matches_execution = || {
            matches!(
                view.read_execution(),
                PaneReading::Present { root, provider: PaneProvider::Execution(provider) }
                    if root == expected.root && provider == expected.provider_process
            )
        };
        if !matches_execution() {
            return None;
        }

        let host = HerdrHost::new(entry.endpoint.clone(), transport);
        let result = read(&host, HostSessionRef::herdr_pane(view.pane_id()));
        if result.is_ok() && !matches_execution() {
            return None;
        }
        Some((host.kind().as_str(), result))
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
        let create = |evidence| {
            PlacedPendingTarget::new(
                registered.endpoint.clone(),
                Arc::new(registered.transport.clone()),
                stored,
                evidence,
            )
        };
        let evidence = self.existing_mutation_evidence(stored);
        #[cfg(any(test, feature = "test-support"))]
        if let Some((witness, os)) = &self.reads {
            return create(fixture::evidence(stored, witness, evidence))
                .map(|target| target.with_reads(os.clone()));
        }
        create(evidence)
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
        let create =
            |evidence: Result<ExistingMutationEvidence, super::herdr::policy::Unverified>| {
                self.endpoints.iter().find_map(|registered| {
                    let transport: Arc<dyn HerdrTransport> = Arc::new(registered.transport.clone());
                    HerdrTarget::new_with_evidence_result(
                        registered.endpoint.clone(),
                        transport,
                        stored,
                        evidence.clone(),
                    )
                })
            };
        #[cfg(any(test, feature = "test-support"))]
        if let Some((witness, os)) = &self.reads {
            return create(fixture::evidence(stored, witness, evidence))
                .map(|target| target.with_reads(os.clone()));
        }
        create(evidence)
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
    ) -> Option<super::herdr_gate::retired_execution::RetiredProbe> {
        use super::herdr_gate::retired_execution::RetiredProbe;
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
        let host = HerdrHost::new(endpoint.clone(), transport.clone());
        Self {
            endpoint,
            transport,
            host,
        }
    }
}

static EMPTY: HerdrRegistry = HerdrRegistry::EMPTY;
type Build<'a> = dyn Fn(&BootSessionHosts) -> &'a HerdrRegistry + 'a;

fn cached_registry<'a>(
    cell: &'a OnceLock<HerdrRegistry>,
    supply: impl FnOnce(&Build<'a>) -> Option<&'a HerdrRegistry>,
) -> &'a HerdrRegistry {
    if let Some(registry) = cell.get() {
        return registry;
    }
    supply(&move |boot| cell.get_or_init(|| HerdrRegistry::build(boot))).unwrap_or(&EMPTY)
}

pub fn registry() -> &'static HerdrRegistry {
    static REGISTRY: OnceLock<HerdrRegistry> = OnceLock::new();
    let supply =
        |build: &Build<'static>| crate::config::session_hosts::with_boot(|boot| boot.map(build));
    #[cfg(any(test, feature = "test-support"))]
    let supply = isolated_supply(supply);
    cached_registry(&REGISTRY, supply)
}

#[cfg(any(test, feature = "test-support"))]
fn isolated_supply(
    _boot: impl FnOnce(&Build<'static>) -> Option<&'static HerdrRegistry>,
) -> impl FnOnce(&Build<'static>) -> Option<&'static HerdrRegistry> {
    |_| FORCED.with(|forced| forced.get())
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
    force_shared_for_test(Box::leak(Box::new(registry)))
}

#[cfg(any(test, feature = "test-support"))]
pub fn force_shared_for_test(registry: &'static HerdrRegistry) -> ForcedRegistry {
    ForcedRegistry(FORCED.with(|forced| forced.replace(Some(registry))))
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

#[cfg(any(test, feature = "test-support"))]
mod fixture {
    use super::super::herdr::policy::Unverified;
    use super::*;
    pub(super) fn evidence(
        stored: &HostedExecution,
        witness: &Result<ServerWitness, Unverified>,
        evidence: Result<ExistingMutationEvidence, Unverified>,
    ) -> Result<ExistingMutationEvidence, Unverified> {
        match (witness, stored.location.as_ref(), evidence) {
            (Ok(witness), Some(location), Ok(evidence))
                if evidence.startup.is_none() && evidence.grant.is_none() =>
            {
                use crate::services::herdr_launch::HerdrLaunchEndpoint;
                let endpoint = HerdrLaunchEndpoint {
                    execution_node: location.execution_node.clone(),
                    config_key: location.endpoint_config_key.clone(),
                    socket_addr: location.socket_addr.clone(),
                    herdr_session: location.named_session.clone(),
                };
                Ok(ExistingMutationEvidence {
                    startup: None,
                    grant: Some(super::super::herdr::policy::permit::grant_for_test(
                        &endpoint,
                        &stored.execution_nonce,
                        witness.clone(),
                    )),
                })
            }
            (Err(reason), _, Ok(evidence))
                if evidence.startup.is_none() && evidence.grant.is_none() =>
            {
                Err(*reason)
            }
            (_, _, evidence) => evidence,
        }
    }
}
