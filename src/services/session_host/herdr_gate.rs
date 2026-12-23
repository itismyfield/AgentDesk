//! Mutation gate for one recorded pane: admission, endpoint policy, exact execution.
//! Every write stays pinned to the server that the policy permitted.

#[cfg(unix)]
#[path = "herdr_gate/root_replaced.rs"]
pub(crate) mod root_replaced;

#[path = "herdr_gate/legacy_return.rs"]
pub mod legacy_return;

#[cfg(unix)]
#[path = "herdr_gate/hold_bound_capture.rs"]
pub mod hold_bound_capture;

#[path = "herdr_gate/closing.rs"]
mod closing;
#[cfg(unix)]
#[path = "herdr_gate/placed_pending.rs"]
pub mod placed_pending;
pub use closing::execution_closing;
#[cfg(any(test, feature = "test-support"))]
pub use closing::shut_execution_for_test;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, UNIX_EPOCH};

use super::adopted::{AdoptedPane, AdoptedStanding};
use super::herdr::contract::{
    self, CloseEffect, ForegroundProcesses, HerdrTransport, ServerWitness, WriteAdmission,
};
use super::herdr::model::{HerdrCall, HerdrEndpoint, HerdrRequest};
use super::herdr::observe::{self, RestoreResume, RestoreUnverified};
use super::herdr::pane_probe::{self, EvidenceGap, HostOs, PaneProcesses, ProbeRequest, ProcessOs};
use super::herdr::policy::Unverified;
use super::herdr::policy::permit::{ExistingMutationEvidence, ExistingMutationPermit};
use super::herdr::provenance;
use super::model::{HostError, HostKey, HostKind, HostMutation, HostPresence, HostRefusal};
use super::termination::CloseAuthority;
use crate::db::dispatched_sessions::hosted_execution::{
    ExpectedExecution, HostedExecution, HostedLocation, HostedState, ProcessStamp,
};
use crate::services::herdr_admission::{self, StopCause};
use crate::services::session_host::{HostKindMarker, read_host_kind_marker};

/// Why the gate let nothing through; every case is decided before any input is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HerdrGateRefusal {
    AdmissionStopped(StopCause),
    /// The server resumes agents when it restores.
    RestoreOn,
    RestoreUnverified(RestoreUnverified),
    PolicyUnverified(Unverified),
    /// The row holds no Pending or Bound execution with a location and launch evidence.
    NoStoredExecution,
    /// The logical key's `.host_kind` marker names another host.
    MarkerOtherHost,
    /// The marker is absent, unrecognized or unreadable.
    MarkerUnverified,
    /// A pane reading came from another server than the permitted witness.
    ServerChanged,
    /// The pane did not read as one root shell running one provider; `transient` marks a gap
    /// the next whole judgment may not meet.
    PaneUnverified {
        transient: bool,
    },
    OtherNonce,
    RootReplaced,
    ProviderReplaced,
    TerminateUnsupportedServer,
    MutationBusy,
    ExecutionClosing,
    ExternalOwned,
    ConversationUnproven,
    ConversationMoved,
}

/// What one server reports of the recorded pane: a reading for a reconnect or a retire, never an
/// input judgment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneReading {
    /// A complete snapshot of the server has no such pane.
    Missing,
    Unreadable(String),
    Present {
        root: ProcessStamp,
        provider: PaneProvider,
    },
}

#[derive(Debug)]
enum WitnessChanged {
    Snapshot,
    Processes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneProvider {
    /// The root shell is the only foreground process.
    Exited,
    /// The one foreground child of the root shell, its environment naming this execution.
    Execution(ProcessStamp),
    Unverified(EvidenceGap),
}

/// What an input does to the pane: a cancel key only stops work, so admission lets it through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mutation {
    Input,
    Cancel,
    Terminate,
}

/// How long a read-only confirmation reads a pane again past a gap a short-lived process leaves.
const CONFIRM_WINDOW: Duration = Duration::from_secs(2);

/// Herdr key names a cancel judgment may carry.
const CANCEL_KEYS: &[&str] = &["esc", "ctrl+c"];
const PASTE_START: &str = "\x1b[200~";
const PASTE_END: &str = "\x1b[201~";

use super::herdr_host::typed_key_name as herdr_key;

#[derive(Default)]
struct ExecutionFence {
    state: Mutex<(bool, bool)>, // active permit, closing
}

struct MutationPermit {
    fence: Arc<ExecutionFence>,
}
impl Drop for MutationPermit {
    fn drop(&mut self) {
        self.fence
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .0 = false;
    }
}

type FenceKey = (String, String, String, String, String, String);

fn execution_fences() -> &'static Mutex<HashMap<FenceKey, Arc<ExecutionFence>>> {
    static FENCES: OnceLock<Mutex<HashMap<FenceKey, Arc<ExecutionFence>>>> = OnceLock::new();
    FENCES.get_or_init(Default::default)
}

fn execution_fence(endpoint: &HerdrEndpoint, pane: &str, nonce: &str) -> Arc<ExecutionFence> {
    fence_at((
        endpoint.execution_node().to_string(),
        endpoint.config_key().to_string(),
        endpoint.socket_path().to_string_lossy().into_owned(),
        endpoint.herdr_session().to_string(),
        pane.to_string(),
        nonce.to_string(),
    ))
}

fn fence_at(key: FenceKey) -> Arc<ExecutionFence> {
    // Closing tombstones must outlive targets so a fresh target cannot reuse an uncertain nonce.
    execution_fences()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(key)
        .or_default()
        .clone()
}

/// Restores the fence a restart lost for a Bound execution a reconnect matched exactly, so a
/// notice admission finds it; an existing entry keeps its closing tombstone.
pub fn restore_execution_fence(stored: &HostedExecution) -> bool {
    stored_fence(stored).is_some()
}

pub fn close_execution_fence(
    stored: &HostedExecution,
) -> Result<TerminationFence, HerdrGateRefusal> {
    stored_fence(stored)
        .ok_or(HerdrGateRefusal::NoStoredExecution)?
        .exclude_termination()
}

fn stored_fence(stored: &HostedExecution) -> Option<Arc<ExecutionFence>> {
    let (location, expected) = (stored.location.as_ref()?, stored.expected.as_ref()?);
    if !matches!(stored.state, HostedState::Bound)
        || expected.binding_nonce != stored.execution_nonce
    {
        return None;
    }
    Some(fence_at((
        location.execution_node.clone(),
        location.endpoint_config_key.clone(),
        std::path::Path::new(&location.socket_addr)
            .to_string_lossy()
            .into_owned(),
        location.named_session.clone(),
        location.pane_id.clone(),
        stored.execution_nonce.clone(),
    )))
}

impl ExecutionFence {
    fn acquire(self: &Arc<Self>, mutation: Mutation) -> Result<MutationPermit, HerdrGateRefusal> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.0 {
            return Err(HerdrGateRefusal::MutationBusy);
        }
        if state.1 && mutation != Mutation::Terminate {
            return Err(HerdrGateRefusal::ExecutionClosing);
        }
        state.0 = true;
        Ok(MutationPermit {
            fence: self.clone(),
        })
    }

    fn exclude_termination(self: &Arc<Self>) -> Result<TerminationFence, HerdrGateRefusal> {
        let permit = self.acquire(Mutation::Terminate)?;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let was_closing = state.1;
        state.1 = true;
        Ok(TerminationFence(permit, was_closing))
    }
}

pub fn try_notice_fence<R>(
    endpoint: &crate::config::session_hosts::ChannelEndpoint,
    nonce: &str,
    start: impl FnOnce() -> R,
) -> Result<R, HerdrGateRefusal> {
    let fences = execution_fences()
        .try_lock()
        .map_err(|_| HerdrGateRefusal::NoStoredExecution)?;
    let mut candidates = fences
        .iter()
        .filter(|((node, key, socket, session, _, execution), _)| {
            node == &endpoint.execution_node
                && key == &endpoint.key
                && std::path::Path::new(socket) == endpoint.socket_path
                && session == &endpoint.herdr_session
                && execution == nonce
        });
    let fence = candidates
        .next()
        .map(|(_, fence)| fence.clone())
        .ok_or(HerdrGateRefusal::NoStoredExecution)?;
    if candidates.next().is_some() {
        return Err(HerdrGateRefusal::NoStoredExecution);
    }
    drop(fences);
    let state = fence.state.try_lock().map_err(|error| match error {
        std::sync::TryLockError::WouldBlock => HerdrGateRefusal::MutationBusy,
        std::sync::TryLockError::Poisoned(_) => HerdrGateRefusal::NoStoredExecution,
    })?;
    if state.1 {
        return Err(HerdrGateRefusal::ExecutionClosing);
    }
    if state.0 {
        return Err(HerdrGateRefusal::MutationBusy);
    }
    let result = start();
    drop(state);
    Ok(result)
}

pub struct TerminationFence(MutationPermit, bool);
impl TerminationFence {
    /// A pre-write refusal can reopen only this execution, never a successor nonce.
    pub fn reopen(&self) {
        self.0
            .fence
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .1 = self.1;
    }
}

/// One gate decision; only the gate makes one, and one send consumes it.
struct Judged {
    witness: ServerWitness,
    mutation: Mutation,
    _permit: Option<MutationPermit>,
}

struct PaneGate {
    endpoint: HerdrEndpoint,
    transport: Arc<dyn HerdrTransport>,
    pane: String,
    nonce: String,
    logical_key: String,
    adopted: Option<HostedExecution>,
    expected: Option<ExpectedExecution>,
    read_restore: fn(&dyn HerdrTransport, &HerdrEndpoint) -> RestoreResume,
    evidence: Result<ExistingMutationEvidence, Unverified>,
    os: Arc<dyn ProcessOs>,
    next_id: AtomicU64,
    /// The latest judgment, waiting for the send it admits.
    pinned: Mutex<Option<Judged>>,
    /// How many writes were sent, and the server the latest one went to.
    last_sent: Mutex<(u64, Option<ServerWitness>)>,
    fence: Arc<ExecutionFence>,
    /// An operator asked a terminate to stand on the exact pane proof when the marker is absent.
    marker_absent_by_pane: bool,
}

/// A recorded Herdr pane on this node's registered endpoint; every input to it passes the gate.
/// Its calls block on the socket, so callers stay off the async runtime.
#[derive(Clone)]
pub struct HerdrTarget(Arc<PaneGate>);

impl std::fmt::Debug for HerdrTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HerdrTarget")
            .field("endpoint", &self.0.endpoint.config_key())
            .field("pane", &self.0.pane)
            .field("nonce", &self.0.nonce)
            .finish()
    }
}

impl PartialEq for HerdrTarget {
    fn eq(&self, other: &Self) -> bool {
        (&self.0.endpoint, &self.0.pane, &self.0.nonce)
            == (&other.0.endpoint, &other.0.pane, &other.0.nonce)
    }
}

impl Eq for HerdrTarget {}

/// E7 over the production OS reads.
fn read_restore_off(transport: &dyn HerdrTransport, endpoint: &HerdrEndpoint) -> RestoreResume {
    observe::read_restore_resume(transport, endpoint)
}

/// The stored location names exactly this endpoint.
pub(super) fn on_endpoint(location: &HostedLocation, endpoint: &HerdrEndpoint) -> bool {
    location.execution_node == endpoint.execution_node()
        && location.endpoint_config_key == endpoint.config_key()
        && std::path::Path::new(&location.socket_addr) == endpoint.socket_path()
        && location.named_session == endpoint.herdr_session()
}

enum PinnedClose<'a> {
    Checked(&'a CloseAuthority),
    #[cfg(unix)]
    PlacedRecovery(&'a WriteAdmission),
}

impl HerdrTarget {
    #[cfg(any(test, feature = "test-support"))]
    pub fn new_for_test(
        endpoint: HerdrEndpoint,
        transport: Arc<dyn HerdrTransport>,
        stored: &HostedExecution,
    ) -> Option<Self> {
        Self::new(endpoint, transport, stored)
    }

    /// A Pending or Bound execution with launch evidence, located on `endpoint`; no I/O.
    pub(crate) fn new(
        endpoint: HerdrEndpoint,
        transport: Arc<dyn HerdrTransport>,
        stored: &HostedExecution,
    ) -> Option<Self> {
        Self::new_with_evidence(
            endpoint,
            transport,
            stored,
            ExistingMutationEvidence::default(),
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn new_with_evidence_for_test(
        endpoint: HerdrEndpoint,
        transport: Arc<dyn HerdrTransport>,
        stored: &HostedExecution,
        evidence: ExistingMutationEvidence,
    ) -> Option<Self> {
        Self::new_with_evidence(endpoint, transport, stored, evidence)
    }

    /// Evidence is loaded by the async owner; judging never queries its store.
    pub(crate) fn new_with_evidence(
        endpoint: HerdrEndpoint,
        transport: Arc<dyn HerdrTransport>,
        stored: &HostedExecution,
        evidence: ExistingMutationEvidence,
    ) -> Option<Self> {
        Self::new_with_evidence_result(endpoint, transport, stored, Ok(evidence))
    }

    pub(crate) fn new_with_evidence_result(
        endpoint: HerdrEndpoint,
        transport: Arc<dyn HerdrTransport>,
        stored: &HostedExecution,
        evidence: Result<ExistingMutationEvidence, Unverified>,
    ) -> Option<Self> {
        let live = matches!(stored.state, HostedState::Pending | HostedState::Bound);
        if !live || stored.expected.as_ref()?.binding_nonce != stored.execution_nonce {
            return None;
        }
        Self::from_location(endpoint, transport, stored, evidence)
    }

    fn from_location(
        endpoint: HerdrEndpoint,
        transport: Arc<dyn HerdrTransport>,
        stored: &HostedExecution,
        evidence: Result<ExistingMutationEvidence, Unverified>,
    ) -> Option<Self> {
        let location = stored.location.as_ref()?;
        if !on_endpoint(location, &endpoint) {
            return None;
        }
        Some(Self(Arc::new(PaneGate {
            fence: execution_fence(&endpoint, &location.pane_id, &stored.execution_nonce),
            endpoint,
            transport,
            pane: location.pane_id.clone(),
            nonce: stored.execution_nonce.clone(),
            logical_key: stored.owner.logical_key.clone(),
            adopted: stored.external().is_some().then(|| stored.clone()),
            expected: stored.expected.clone(),
            read_restore: read_restore_off,
            evidence,
            os: Arc::new(HostOs),
            next_id: AtomicU64::new(1),
            pinned: Mutex::new(None),
            last_sent: Mutex::new((0, None)),
            marker_absent_by_pane: false,
        })))
    }

    /// A terminate admits an absent `.host_kind` marker; the close still needs the recorded root
    /// shell, provider and binding nonce. A shared target is returned unchanged.
    pub fn verified_by_pane(self) -> Self {
        match Arc::try_unwrap(self.0) {
            Ok(gate) => Self(Arc::new(PaneGate {
                marker_absent_by_pane: true,
                ..gate
            })),
            Err(shared) => Self(shared),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_reads(
        self,
        read_restore: fn(&dyn HerdrTransport, &HerdrEndpoint) -> RestoreResume,
        os: Arc<dyn ProcessOs>,
    ) -> Self {
        let gate = Arc::try_unwrap(self.0).unwrap_or_else(|_| panic!("unshared target"));
        Self(Arc::new(PaneGate {
            read_restore,
            os,
            ..gate
        }))
    }

    /// Test seam: holds this pane's execution fence for `mutation` until the guard drops.
    #[cfg(all(any(test, feature = "test-support"), unix))]
    pub fn acquire_for_test(
        &self,
        mutation: Mutation,
    ) -> Result<impl Sized + use<>, HerdrGateRefusal> {
        self.0.fence.acquire(mutation)
    }

    /// Keeps this nonce closed and excludes all pane writes through settlement.
    pub fn termination_fence(&self) -> Result<TerminationFence, HerdrGateRefusal> {
        self.0.refuse_external_close()?;
        self.0.fence.exclude_termination()
    }

    pub fn revalidate_termination_reads(&self) -> Result<ServerWitness, HerdrGateRefusal> {
        self.0.restore_witness(Mutation::Terminate)
    }

    pub fn provider_absent(&self) -> Result<bool, String> {
        let expected = self
            .0
            .expected
            .as_ref()
            .ok_or("provider evidence missing")?;
        match pane_probe::recorded_process(self.0.os.as_ref(), &expected.provider_process) {
            pane_probe::RecordedProcess::ExactAlive => Ok(false),
            pane_probe::RecordedProcess::ProvenAbsent | pane_probe::RecordedProcess::Replaced => {
                Ok(true)
            }
            pane_probe::RecordedProcess::Unreadable => Err("provider unreadable".into()),
        }
    }

    pub fn pane_id(&self) -> &str {
        &self.0.pane
    }

    /// The execution this target is pinned to.
    pub fn execution_nonce(&self) -> &str {
        &self.0.nonce
    }

    /// Judges the next input and keeps the judgment for the send that follows it.
    pub fn pin(&self, mutation: Mutation) -> Result<(), HerdrGateRefusal> {
        let mut pinned = self.0.pinned.lock().unwrap_or_else(PoisonError::into_inner);
        *pinned = None;
        if mutation == Mutation::Terminate {
            self.0.refuse_external_close()?;
        }
        let judged = self.0.fence.acquire(mutation).and_then(|permit| {
            self.0.judge(mutation).map(|mut judged| {
                judged._permit = Some(permit);
                judged
            })
        });
        // A refusal also drops an older judgment, so no later send can use it.
        match judged {
            Ok(judged) => {
                *pinned = Some(judged);
                Ok(())
            }
            Err(refusal) => {
                *pinned = None;
                Err(refusal)
            }
        }
    }

    /// How many writes this gate has sent.
    pub(crate) fn writes_sent(&self) -> u64 {
        self.0
            .last_sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .0
    }

    /// An input judged again to follow the `writes`-th write: unless that write is still the
    /// latest and went to the judged server, the judgment is dropped unsent.
    pub(crate) fn pin_after_write(&self, writes: u64) -> Result<(), HerdrGateRefusal> {
        self.pin(Mutation::Input)?;
        let last = self
            .0
            .last_sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut pinned = self.0.pinned.lock().unwrap_or_else(PoisonError::into_inner);
        match (pinned.as_ref(), &*last) {
            (Some(judged), (sent, Some(server)))
                if *sent == writes && judged.witness == *server =>
            {
                Ok(())
            }
            _ => {
                *pinned = None;
                Err(HerdrGateRefusal::ServerChanged)
            }
        }
    }

    pub(crate) fn pin_terminate_fenced(
        &self,
        fence: &TerminationFence,
    ) -> Result<(), HerdrGateRefusal> {
        if !Arc::ptr_eq(&self.0.fence, &fence.0.fence) {
            return Err(HerdrGateRefusal::OtherNonce);
        }
        let judged = self.0.judge(Mutation::Terminate)?;
        *self.0.pinned.lock().unwrap_or_else(PoisonError::into_inner) = Some(judged);
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn pin_terminate_for_test(&self) -> Result<(), HerdrGateRefusal> {
        self.pin_terminate()
    }

    /// Pins only a termination judgment; ordinary stop verdicts grant no close authority.
    pub(crate) fn pin_terminate(&self) -> Result<(), HerdrGateRefusal> {
        self.pin(Mutation::Terminate)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn send_close_pinned_for_test(&self) -> CloseEffect {
        self.send_close_pinned(CloseAuthority::Operator)
    }

    pub(crate) fn send_close_pinned(&self, authority: CloseAuthority) -> CloseEffect {
        self.write_pinned_close(PinnedClose::Checked(&authority))
    }

    fn write_pinned_close(&self, authority: PinnedClose<'_>) -> CloseEffect {
        if self.0.refuse_external_close().is_err() {
            return CloseEffect::NotSent(super::adopted::EXTERNAL_OWNED.into());
        }
        let judged = self
            .0
            .pinned
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(judged) = judged else {
            return CloseEffect::NotSent("herdr_close_without_gate_judgment".into());
        };
        let call = close_call(&self.0.next_id, &self.0.pane);
        if !request_matches(judged.mutation, &call.request) {
            return CloseEffect::NotSent("herdr_close_without_terminate_judgment".into());
        }
        let admission = match authority {
            PinnedClose::Checked(authority) if !authority.permits(self) => {
                return CloseEffect::NotSent("herdr_terminate_disabled".into());
            }
            PinnedClose::Checked(_) => None,
            #[cfg(unix)]
            PinnedClose::PlacedRecovery(admission) => Some(admission),
        };
        #[cfg(any(test, feature = "test-support"))]
        if self.0.endpoint.mode() == crate::config::session_hosts::EndpointMode::UserDefault {
            super::herdr::policy::permit::EVENTS.with(|events| events.borrow_mut().push("Close"));
        }
        let result = deliver_close(self.0.transport.as_ref(), &judged.witness, &call, admission);
        if matches!(
            result,
            CloseEffect::Acknowledged | CloseEffect::Indeterminate(_)
        ) {
            self.0
                .fence
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .1 = true;
        }
        result
    }

    /// Drops a judgment no send will use, so a later send without its own judgment writes nothing.
    pub fn discard_pin(&self) {
        let mut pinned = self.0.pinned.lock().unwrap_or_else(PoisonError::into_inner);
        *pinned = None;
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn send_text_for_test(&self, text: &str) -> Result<HostMutation, HostError> {
        self.send_text(text)
    }

    pub(crate) fn send_text(&self, text: &str) -> Result<HostMutation, HostError> {
        let pane_id = self.0.pane.clone();
        let text = text.to_string();
        self.send_content(HerdrRequest::PaneSendText { pane_id, text })
    }

    /// One bracketed paste, as tmux `paste-buffer -p` delivers it; a body holding the end
    /// marker would close the paste early, so it is refused unsent.
    pub(crate) fn send_paste(&self, text: &str) -> Result<HostMutation, HostError> {
        if text.contains(PASTE_END) {
            self.discard_pin();
            return Ok(refused("paste_end_marker_in_text"));
        }
        self.send_text(&format!("{PASTE_START}{text}{PASTE_END}"))
    }

    /// One line and Enter in a single input, so the line never lands without its Enter; a line
    /// holding a control character is refused unsent.
    pub(crate) fn send_line(&self, text: &str) -> Result<HostMutation, HostError> {
        if text.is_empty() || text.chars().any(char::is_control) {
            self.discard_pin();
            return Ok(refused("line_not_single"));
        }
        let (pane_id, text) = (self.0.pane.clone(), text.to_string());
        let keys = vec![herdr_key(HostKey::Enter).to_string()];
        self.send_content(HerdrRequest::PaneSendInput {
            pane_id,
            text,
            keys,
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn send_keys_for_test(&self, keys: &[HostKey]) -> Result<HostMutation, HostError> {
        self.send_keys(keys)
    }

    pub(crate) fn send_keys(&self, keys: &[HostKey]) -> Result<HostMutation, HostError> {
        let pane_id = self.0.pane.clone();
        let keys = keys.iter().map(|key| herdr_key(*key).to_string()).collect();
        self.send_pinned(HerdrRequest::PaneSendKeys { pane_id, keys })
    }

    #[cfg(unix)]
    pub fn pinned_key_host(&self) -> impl super::InteractiveSessionHost {
        use super::{herdr_host::HerdrHost, herdr_registry::Shared};

        HerdrHost::with_pinned_keys(
            self.0.endpoint.clone(),
            Shared::new(self.0.transport.clone()),
            self.clone(),
        )
    }

    /// The stop owner already pinned Cancel; sending Escape consumes that same judgment.
    pub fn interrupt(&self) -> Result<HostMutation, HostError> {
        self.send_keys(&[HostKey::Escape])
    }

    /// Content passes the owner fence first; a refused write drops its judgment unsent.
    fn send_content(&self, request: HerdrRequest) -> Result<HostMutation, HostError> {
        let mut sent = None;
        let physical = format!(
            "{}#{}",
            self.0.endpoint.socket_path().display(),
            self.0.pane
        );
        let fence = crate::services::tui_input::writer_lease::content("herdr", &physical, || {
            sent = Some(self.send_pinned(request));
            Ok(())
        });
        match (fence, sent) {
            (Ok(()), Some(sent)) => sent,
            _ => {
                self.discard_pin();
                Ok(refused("owner_content_fence"))
            }
        }
    }

    /// Sends `request` to the server the pinned judgment named, consuming it; without one
    /// nothing is written.
    fn send_pinned(&self, request: HerdrRequest) -> Result<HostMutation, HostError> {
        let judged = self
            .0
            .pinned
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        match judged {
            Some(judged) => self.0.send(judged, request),
            None => Ok(refused("herdr_input_without_gate_judgment")),
        }
    }

    /// A read of the pane's screen; `scroll_back` follows the tmux capture convention.
    pub fn capture(&self, scroll_back: i32) -> Option<String> {
        self.capture_checked(scroll_back).ok()
    }

    /// [`Self::capture`] that keeps why a read was refused, for a caller that reports it.
    pub fn capture_checked(&self, scroll_back: i32) -> Result<String, HostError> {
        self.read(contract::capture_request(&self.0.pane, scroll_back))
    }

    /// The same read with ANSI styling kept, under the same source and truncation checks.
    pub fn capture_ansi(&self, scroll_back: i32) -> Option<String> {
        self.read(contract::capture_ansi_request(&self.0.pane, scroll_back))
            .ok()
    }

    fn read(&self, request: HerdrRequest) -> Result<String, HostError> {
        let call = self.0.call(request);
        let (outcome, _) = self.0.transport.call(&call);
        contract::capture_result(&call, outcome, &self.0.pane).inspect_err(|why| {
            tracing::warn!(pane = %self.0.pane, ?why, "herdr gate: pane read refused");
        })
    }

    /// Whether a complete snapshot of the endpoint shows the pane.
    pub(crate) fn present(&self) -> bool {
        let call = self.0.call(HerdrRequest::SessionSnapshot {});
        let (outcome, _) = self.0.transport.call(&call);
        contract::snapshot_observation(&call, outcome, &self.0.pane).presence()
            == HostPresence::Present
    }

    /// Whether the stored execution still runs in the pane, read on one server.
    pub fn execution_alive(&self) -> bool {
        self.0
            .transport
            .server_witness()
            .is_ok_and(|witness| self.0.verify_pane(&witness).is_ok())
    }

    /// The same read for an attach or reconnect: a gap a short-lived pane process leaves, as the
    /// launch probe allows, is read again for a moment on the same server; each attempt is the whole proof.
    pub fn execution_confirmed(&self) -> bool {
        let witness = self.0.transport.server_witness();
        let confirmed = witness
            .map_err(|why| format!("{why:?}"))
            .and_then(|witness| {
                let verified = self.0.verify_pane_within(&witness, CONFIRM_WINDOW);
                verified.map_err(|refusal| format!("{refusal:?}"))
            });
        if let Err(why) = &confirmed {
            tracing::info!(pane = %self.0.pane, %why, "herdr gate: execution not confirmed");
        }
        confirmed.is_ok()
    }
}

impl AdoptedPane for HerdrTarget {
    fn standing(&self) -> Result<AdoptedStanding, String> {
        let gate = &self.0;
        let live = gate.restore_witness(Mutation::Cancel).and_then(|witness| {
            gate.verify_pane_within(&witness, CONFIRM_WINDOW)?;
            gate.verify_conversation()
        });
        match live {
            Ok(()) => Ok(AdoptedStanding::Live),
            Err(HerdrGateRefusal::ConversationMoved) => Ok(AdoptedStanding::Moved),
            Err(_) if self.provider_absent() == Ok(true) => Ok(AdoptedStanding::Ended),
            Err(refusal) => Err(format!("{refusal:?}")),
        }
    }
}

/// The close of `pane`; every close this gate sends is built here.
pub(crate) fn close_call(next_id: &AtomicU64, pane: &str) -> HerdrCall {
    next_call(
        next_id,
        HerdrRequest::PaneClose {
            pane_id: pane.to_string(),
        },
    )
}

/// Sends a close only on a connection to `witness`'s server.
fn deliver_close(
    transport: &dyn HerdrTransport,
    witness: &ServerWitness,
    call: &HerdrCall,
    admission: Option<&WriteAdmission>,
) -> CloseEffect {
    let outcome = transport.call_with_admission(call, witness, admission);
    contract::close_result(call, outcome)
}

fn next_call(next_id: &AtomicU64, request: HerdrRequest) -> HerdrCall {
    let id = next_id.fetch_add(1, Ordering::Relaxed);
    HerdrCall {
        id: format!("adk-input-{id}"),
        request,
    }
}

/// The reads of one pane on one transport, shared by the input gate and the read-only view.
struct Reads<'a> {
    transport: &'a dyn HerdrTransport,
    next_id: &'a AtomicU64,
    pane: &'a str,
    external: bool,
}

pub(super) fn pane_processes(
    transport: &dyn HerdrTransport,
    next_id: &AtomicU64,
    pane: &str,
) -> PaneProcesses {
    Reads {
        transport,
        next_id,
        pane,
        external: true,
    }
    .processes()
}

impl Reads<'_> {
    fn processes(&self) -> PaneProcesses {
        let call = next_call(
            self.next_id,
            HerdrRequest::PaneProcessInfo {
                pane_id: self.pane.to_string(),
            },
        );
        let (outcome, witness) = self.transport.call(&call);
        let read = contract::foreground_result(&call, outcome, self.pane);
        (read.map_err(|error| format!("{error:?}")), witness)
    }

    fn provider_on(
        &self,
        provider: &str,
        nonce: &str,
        os: &dyn ProcessOs,
        witness: &ServerWitness,
        window: Duration,
    ) -> Result<ExpectedExecution, EvidenceGap> {
        let request = ProbeRequest {
            provider,
            nonce,
            external: self.external,
            launched_at: UNIX_EPOCH,
            witness,
            window,
        };
        pane_probe::probe(&|| self.processes(), os, &request)
    }
}

/// A recorded pane read, never written, on this node's registered endpoint. Unlike a target it
/// needs only the stored location, so an execution without launch evidence can still be read.
pub struct HerdrPaneView {
    transport: Arc<dyn HerdrTransport>,
    pane: String,
    nonce: String,
    provider: String,
    external: bool,
    os: Arc<dyn ProcessOs>,
    next_id: AtomicU64,
}

impl HerdrPaneView {
    #[cfg(any(test, feature = "test-support"))]
    pub fn new_for_test(
        endpoint: &HerdrEndpoint,
        transport: Arc<dyn HerdrTransport>,
        stored: &HostedExecution,
    ) -> Option<Self> {
        Self::new(endpoint, transport, stored)
    }

    /// A Pending or Bound execution whose stored location names exactly `endpoint`; no I/O.
    pub(crate) fn new(
        endpoint: &HerdrEndpoint,
        transport: Arc<dyn HerdrTransport>,
        stored: &HostedExecution,
    ) -> Option<Self> {
        let live = matches!(stored.state, HostedState::Pending | HostedState::Bound);
        let location = stored.location.as_ref()?;
        if !live || !on_endpoint(location, endpoint) {
            return None;
        }
        Some(Self {
            transport,
            pane: location.pane_id.clone(),
            nonce: stored.execution_nonce.clone(),
            provider: stored.owner.provider.clone(),
            external: stored.external().is_some(),
            os: Arc::new(HostOs),
            next_id: AtomicU64::new(1),
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_os(self, os: Arc<dyn ProcessOs>) -> Self {
        Self { os, ..self }
    }

    pub fn pane_id(&self) -> &str {
        &self.pane
    }

    /// The pane's presence, root shell and provider, every answer from one server; no input.
    pub fn read_execution(&self) -> PaneReading {
        self.read_execution_with_peer().0
    }

    pub(super) fn read_execution_with_peer(&self) -> (PaneReading, Option<ServerWitness>) {
        let witness = match self.transport.server_witness() {
            Ok(witness) => witness,
            Err(why) => return (PaneReading::Unreadable(format!("{why:?}")), None),
        };
        (self.read_execution_on(&witness), Some(witness))
    }

    fn read_execution_on(&self, witness: &ServerWitness) -> PaneReading {
        self.read_execution_on_checked(witness)
            .unwrap_or_else(|change| {
                let why = match change {
                    WitnessChanged::Snapshot => "snapshot from another server",
                    WitnessChanged::Processes => "processes from another server",
                };
                PaneReading::Unreadable(format!("{why:?}"))
            })
    }

    fn read_execution_on_checked(
        &self,
        witness: &ServerWitness,
    ) -> Result<PaneReading, WitnessChanged> {
        let unreadable = |why: &dyn std::fmt::Debug| PaneReading::Unreadable(format!("{why:?}"));
        let reads = Reads {
            transport: self.transport.as_ref(),
            next_id: &self.next_id,
            pane: &self.pane,
            external: self.external,
        };
        let call = next_call(&self.next_id, HerdrRequest::SessionSnapshot {});
        let (outcome, answered) = self.transport.call(&call);
        match answered.as_ref() {
            Ok(answered) if answered != witness => return Err(WitnessChanged::Snapshot),
            Err(why) => return Ok(unreadable(why)),
            _ => {}
        }
        match contract::snapshot_observation(&call, outcome, &self.pane).presence() {
            HostPresence::Present => {}
            HostPresence::Missing => return Ok(PaneReading::Missing),
            other => return Ok(unreadable(&other)),
        }
        let (read, answered) = reads.processes();
        match answered.as_ref() {
            Ok(answered) if answered != witness => return Err(WitnessChanged::Processes),
            Err(why) => return Ok(unreadable(why)),
            _ => {}
        }
        let (root, foreground) = match read {
            Ok((Some(root), ForegroundProcesses::Listed(foreground))) => (root, foreground),
            other => return Ok(unreadable(&other)),
        };
        let root = match self.os.start(root) {
            Ok(start) => ProcessStamp {
                pid: root,
                start: pane_probe::start_text(start.identity),
            },
            Err(why) => return Ok(unreadable(&why)),
        };
        let provider = if foreground == [root.pid] {
            PaneProvider::Exited
        } else {
            match reads.provider_on(
                &self.provider,
                &self.nonce,
                self.os.as_ref(),
                witness,
                Duration::ZERO,
            ) {
                Ok(now) if now.root == root => PaneProvider::Execution(now.provider_process),
                Ok(_) => PaneProvider::Unverified(EvidenceGap::Replaced),
                Err(gap) => PaneProvider::Unverified(gap),
            }
        };
        Ok(PaneReading::Present { root, provider })
    }

    /// `confirmed_ended` of `reading` over this view's process reads.
    pub fn ended(&self, record: &HostedExecution, reading: &PaneReading) -> bool {
        confirmed_ended(self.os.as_ref(), record, reading)
    }
}

fn confirmed_ended(os: &dyn ProcessOs, record: &HostedExecution, reading: &PaneReading) -> bool {
    ended_across(os, record, reading, &|| None)
}

/// `record`'s execution is over: its pane is gone, or a lone shell is left that is its recorded
/// root or outlives both recorded processes; only that last check reads the OS and `rebooted`.
fn ended_across(
    os: &dyn ProcessOs,
    record: &HostedExecution,
    reading: &PaneReading,
    rebooted: &dyn Fn() -> Option<provenance::StartIdentity>,
) -> bool {
    match reading {
        PaneReading::Missing => true,
        PaneReading::Present {
            root,
            provider: PaneProvider::Exited,
        } => record.expected.as_ref().is_some_and(|expected| {
            if expected.root == *root {
                return true;
            }
            let rebooted = rebooted();
            let absent =
                |stamp: &ProcessStamp| pane_probe::original_gone(os, stamp, rebooted).is_ok();
            absent(&expected.root) && absent(&expected.provider_process)
        }),
        PaneReading::Present { .. } | PaneReading::Unreadable(_) => false,
    }
}

fn refused(why: &str) -> HostMutation {
    HostMutation::Refused(HostRefusal::Precondition(why.to_string()))
}

fn pane_of(request: &HerdrRequest) -> Option<&str> {
    match request {
        HerdrRequest::PaneSendText { pane_id, .. }
        | HerdrRequest::PaneSendKeys { pane_id, .. }
        | HerdrRequest::PaneSendInput { pane_id, .. }
        | HerdrRequest::PaneClose { pane_id } => Some(pane_id),
        _ => None,
    }
}

fn cancel_only(request: &HerdrRequest) -> bool {
    matches!(request, HerdrRequest::PaneSendKeys { keys, .. }
        if !keys.is_empty() && keys.iter().all(|key| CANCEL_KEYS.contains(&key.as_str())))
}

fn request_matches(mutation: Mutation, request: &HerdrRequest) -> bool {
    let close = matches!(request, HerdrRequest::PaneClose { .. });
    (mutation == Mutation::Terminate) == close
        && (mutation != Mutation::Cancel || cancel_only(request))
}

impl PaneGate {
    fn call(&self, request: HerdrRequest) -> HerdrCall {
        next_call(&self.next_id, request)
    }

    /// Admission first (no I/O), the `.host_kind` marker, then endpoint policy and the exact
    /// pane execution on its permitted server.
    fn judge(&self, mutation: Mutation) -> Result<Judged, HerdrGateRefusal> {
        if mutation == Mutation::Terminate {
            self.refuse_external_close()?;
        }
        if mutation == Mutation::Input {
            herdr_admission::check().map_err(HerdrGateRefusal::AdmissionStopped)?;
        }
        let witness = self.restore_witness(mutation)?;
        self.verify_pane(&witness)?;
        self.verify_conversation()?;
        Ok(Judged {
            witness,
            mutation,
            _permit: None,
        })
    }

    fn verify_conversation(&self) -> Result<(), HerdrGateRefusal> {
        let Some(record) = &self.adopted else {
            return Ok(());
        };
        let now = || {
            let sid = record.external()?.provider_session_id.as_str();
            let pid = record.expected.as_ref()?.provider_process.pid;
            let root = super::adopted::provider_root(record)?;
            let provider = &record.owner.provider;
            let now =
                pane_probe::current_conversation(self.os.as_ref(), provider, pid, root.parent()?)?;
            Some(now == sid)
        };
        match now() {
            Some(true) => Ok(()),
            Some(false) => Err(HerdrGateRefusal::ConversationMoved),
            None => Err(HerdrGateRefusal::ConversationUnproven),
        }
    }

    fn refuse_external_close(&self) -> Result<(), HerdrGateRefusal> {
        match self.adopted {
            Some(_) => Err(HerdrGateRefusal::ExternalOwned),
            None => Ok(()),
        }
    }

    fn adopted_marker_absent(&self) -> Result<(), HerdrGateRefusal> {
        match super::pane_state::stored_host_kind(&self.logical_key) {
            HostKindMarker::Absent => {}
            HostKindMarker::Known(_) => return Err(HerdrGateRefusal::MarkerOtherHost),
            _ => return Err(HerdrGateRefusal::MarkerUnverified),
        }
        match pane_probe::stored_nonce_exists(&self.logical_key) {
            Ok(false) => Ok(()),
            Ok(true) => Err(HerdrGateRefusal::OtherNonce),
            Err(_) => Err(HerdrGateRefusal::MarkerUnverified),
        }
    }

    /// The host marker and endpoint policy select the server every later read and write must reach.
    fn restore_witness(&self, mutation: Mutation) -> Result<ServerWitness, HerdrGateRefusal> {
        if mutation == Mutation::Terminate {
            self.refuse_external_close()?;
        }
        if let Some(adoption) = self.adopted.as_ref().and_then(HostedExecution::external) {
            self.adopted_marker_absent()?;
            let witness = self.policy_witness(mutation)?;
            return match witness.identity_text() == adoption.server_identity {
                true => Ok(witness),
                false => Err(HerdrGateRefusal::ServerChanged),
            };
        }
        match read_host_kind_marker(&self.logical_key) {
            HostKindMarker::Known(HostKind::Herdr) => {}
            HostKindMarker::Known(_) => return Err(HerdrGateRefusal::MarkerOtherHost),
            HostKindMarker::Absent
                if self.marker_absent_by_pane && mutation == Mutation::Terminate =>
            {
                tracing::warn!(pane = %self.pane, verify_by_pane = true,
                    "herdr gate: absent marker admitted on the pane proof");
            }
            _ => return Err(HerdrGateRefusal::MarkerUnverified),
        }
        self.policy_witness(mutation)
    }

    fn policy_witness(&self, mutation: Mutation) -> Result<ServerWitness, HerdrGateRefusal> {
        if self.endpoint.mode() == crate::config::session_hosts::EndpointMode::UserDefault {
            let evidence = self
                .evidence
                .as_ref()
                .map_err(|why| HerdrGateRefusal::PolicyUnverified(*why))?;
            let witness = self
                .transport
                .server_witness()
                .map_err(|_| HerdrGateRefusal::PolicyUnverified(Unverified::Peer))?;
            let endpoint = crate::services::herdr_launch::HerdrLaunchEndpoint {
                execution_node: self.endpoint.execution_node().into(),
                config_key: self.endpoint.config_key().into(),
                socket_addr: self.endpoint.socket_path().to_string_lossy().into_owned(),
                herdr_session: self.endpoint.herdr_session().into(),
            };
            let issue = match self.adopted {
                Some(_) => ExistingMutationPermit::issue_adopted,
                None => ExistingMutationPermit::issue,
            };
            return issue(&endpoint, &self.nonce, witness, evidence)
                .map(|permit| permit.witness().clone())
                .map_err(HerdrGateRefusal::PolicyUnverified);
        }
        let witness = match (self.read_restore)(self.transport.as_ref(), &self.endpoint) {
            RestoreResume::Off { witness } => witness,
            RestoreResume::On => return Err(HerdrGateRefusal::RestoreOn),
            RestoreResume::Unverified(RestoreUnverified::VersionNotVerified)
                if mutation == Mutation::Terminate =>
            {
                return Err(HerdrGateRefusal::TerminateUnsupportedServer);
            }
            RestoreResume::Unverified(why) => return Err(HerdrGateRefusal::RestoreUnverified(why)),
        };
        Ok(witness)
    }

    /// The launch's provenance rule read once more on `witness`'s server, within `window`.
    fn provider_on(
        &self,
        expected: &ExpectedExecution,
        witness: &ServerWitness,
        window: Duration,
    ) -> Result<ExpectedExecution, EvidenceGap> {
        let reads = Reads {
            transport: self.transport.as_ref(),
            next_id: &self.next_id,
            pane: &self.pane,
            external: self.adopted.is_some(),
        };
        reads.provider_on(
            &expected.binding_provider,
            &self.nonce,
            self.os.as_ref(),
            witness,
            window,
        )
    }

    /// The provenance rule on `witness`'s server must name the recorded root shell and provider
    /// processes.
    fn verify_pane(&self, witness: &ServerWitness) -> Result<(), HerdrGateRefusal> {
        self.verify_pane_within(witness, Duration::ZERO)
    }

    fn verify_pane_within(
        &self,
        witness: &ServerWitness,
        window: Duration,
    ) -> Result<(), HerdrGateRefusal> {
        #[cfg(any(test, feature = "test-support"))]
        if self.endpoint.mode() == crate::config::session_hosts::EndpointMode::UserDefault {
            super::herdr::policy::permit::EVENTS
                .with(|events| events.borrow_mut().push("exact_identity_probe"));
        }
        let expected = self
            .expected
            .as_ref()
            .ok_or(HerdrGateRefusal::NoStoredExecution)?;
        let now = self.provider_on(expected, witness, window).map_err(|gap| {
            match window.is_zero() {
                true => {
                    tracing::debug!(pane = %self.pane, ?gap, "herdr input gate: pane unverified")
                }
                false => tracing::info!(pane = %self.pane, ?gap, "herdr gate: pane unconfirmed"),
            }
            match gap {
                EvidenceGap::ServerChanged => HerdrGateRefusal::ServerChanged,
                EvidenceGap::NonceMissing | EvidenceGap::OtherNonce(_) => {
                    HerdrGateRefusal::OtherNonce
                }
                gap => HerdrGateRefusal::PaneUnverified {
                    transient: gap.transient(),
                },
            }
        })?;
        pane_probe::verify_expected(
            &now,
            (expected.root.pid, &expected.root.start),
            (
                expected.provider_process.pid,
                &expected.provider_process.start,
            ),
        )
        .map_err(|_| {
            if now.root != expected.root {
                HerdrGateRefusal::RootReplaced
            } else {
                HerdrGateRefusal::ProviderReplaced
            }
        })
    }

    /// Writes `request` only on a connection to the judged server.
    fn send(&self, judged: Judged, request: HerdrRequest) -> Result<HostMutation, HostError> {
        if pane_of(&request) != Some(self.pane.as_str()) {
            return Ok(refused("herdr_input_for_another_pane"));
        }
        if !request_matches(judged.mutation, &request) || judged.mutation == Mutation::Terminate {
            return Ok(refused("herdr_judgment_request_mismatch"));
        }
        if self.adopted.is_some()
            && judged.mutation == Mutation::Cancel
            && !matches!(&request, HerdrRequest::PaneSendKeys { keys, .. } if keys.as_slice() == ["esc"])
        {
            return Ok(refused("external_cancel_is_escape_only"));
        }
        let call = self.call(request);
        #[cfg(any(test, feature = "test-support"))]
        if self.endpoint.mode() == crate::config::session_hosts::EndpointMode::UserDefault {
            super::herdr::policy::permit::EVENTS.with(|events| {
                events.borrow_mut().push(match judged.mutation {
                    Mutation::Input => "Input",
                    Mutation::Cancel => "Cancel",
                    Mutation::Terminate => "Close",
                })
            });
        }
        let write = |witness: &ServerWitness| {
            let mut last = self
                .last_sent
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *last = (last.0 + 1, Some(witness.clone()));
            drop(last);
            self.transport.call_with_witness(&call, witness)
        };
        let outcome = match &self.adopted {
            Some(record) => super::adopted::write_while_bound(record, || {
                self.judge(judged.mutation).map(|now| write(&now.witness))
            }),
            None => Some(Ok(write(&judged.witness))),
        };
        match outcome {
            Some(Ok(outcome)) => contract::mutation_result(&call, outcome, &self.pane),
            Some(Err(why)) => {
                tracing::info!(pane = %self.pane, ?why, "adopted pane changed before its write");
                Ok(refused("external_session_changed"))
            }
            None => Ok(refused("external_session_not_bound")),
        }
    }
}

#[cfg(unix)]
impl From<CloseEffect>
    for crate::services::termination_audit::host_terminate::herdr_terminate::HerdrTerminateResult
{
    fn from(effect: CloseEffect) -> Self {
        match effect {
            CloseEffect::Acknowledged => Self::Acknowledged,
            CloseEffect::NotSent(why) => Self::NotSent(why),
            CloseEffect::Indeterminate(why) => Self::Indeterminate(why),
            CloseEffect::ConfirmationRequired => Self::ConfirmationRequired,
        }
    }
}

/// The bare shell a create left when its reply was lost: removed only while it is still the
/// untouched workspace the create made, and only on the server it was made on.
#[cfg(unix)]
pub(crate) mod residue {
    use std::sync::atomic::AtomicU64;
    use std::thread;
    use std::time::Duration;

    use super::super::herdr::contract::{self, CloseEffect, HerdrTransport, ServerWitness};
    use super::super::herdr::model::{HerdrRequest, HerdrSnapshot, HerdrWorkspace};
    use super::super::herdr::pane_probe::{self, PaneOccupant, ProcessOs, RecordedProcess};
    use super::{WriteAdmission, close_call, deliver_close, next_call};
    use crate::db::dispatched_sessions::hosted_execution::ProcessStamp;

    const GONE_POLLS: u32 = 15;
    const GONE_POLL: Duration = Duration::from_millis(200);

    /// The shell a create left, with its workspace identity and root process.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct CreateResidue {
        pub child_tab: bool,
        pub pane_id: String,
        pub label: String,
        pub token: Option<String>,
        pub root: ProcessStamp,
    }

    /// Reads the residue again on `witness`'s server, closes it, and returns once the pane and its
    /// root shell are both gone; any other reading closes nothing.
    pub(crate) fn dispose_create_residue(
        transport: &dyn HerdrTransport,
        os: &dyn ProcessOs,
        witness: &ServerWitness,
        next_id: &AtomicU64,
        residue: &CreateResidue,
        admission: Option<&WriteAdmission>,
    ) -> Result<(), String> {
        let snapshot = snapshot_on(transport, witness, next_id)?;
        if !untouched(&snapshot, residue) {
            return Err("the residue workspace changed".into());
        }
        let call = next_call(
            next_id,
            HerdrRequest::PaneProcessInfo {
                pane_id: residue.pane_id.clone(),
            },
        );
        let (outcome, answered) = transport.call(&call);
        let read = contract::foreground_result(&call, outcome, &residue.pane_id);
        let reading = (read.map_err(|error| format!("{error:?}")), answered);
        match pane_probe::occupant(reading, os, witness) {
            PaneOccupant::LoneShell { root, .. } if root == residue.root => {}
            other => return Err(format!("the residue pane now reads {other:?}")),
        }
        let closed = deliver_close(
            transport,
            witness,
            &close_call(next_id, &residue.pane_id),
            admission,
        );
        if let CloseEffect::NotSent(detail) = &closed {
            return Err(format!("close not sent: {detail}"));
        }
        for _ in 0..GONE_POLLS {
            let snapshot = snapshot_on(transport, witness, next_id)?;
            let pane_gone = !snapshot
                .panes
                .iter()
                .any(|pane| pane.pane_id == residue.pane_id);
            if pane_gone
                && pane_probe::recorded_process(os, &residue.root) == RecordedProcess::ProvenAbsent
            {
                return Ok(());
            }
            thread::sleep(GONE_POLL);
        }
        Err(format!("residue not confirmed gone after {closed:?}"))
    }

    /// A labeled snapshot that `witness`'s server answered.
    pub(crate) fn snapshot_on(
        transport: &dyn HerdrTransport,
        witness: &ServerWitness,
        next_id: &AtomicU64,
    ) -> Result<HerdrSnapshot, String> {
        let call = next_call(next_id, HerdrRequest::SessionSnapshot {});
        let (outcome, answered) = transport.call(&call);
        if answered.as_ref() != Ok(witness) {
            return Err(format!("snapshot answered by {answered:?}"));
        }
        contract::labeled_snapshot(&call, outcome)
    }

    pub(crate) fn close_workspace_on(
        transport: &dyn HerdrTransport,
        witness: &ServerWitness,
        next_id: &AtomicU64,
        workspace_id: &str,
    ) -> bool {
        let call = next_call(
            next_id,
            HerdrRequest::WorkspaceClose {
                workspace_id: workspace_id.to_owned(),
                close_group: false,
            },
        );
        deliver_close(transport, witness, &call, None) == CloseEffect::Acknowledged
    }

    /// The launch identity must name exactly one workspace, with only the residue pane.
    fn untouched(snapshot: &HerdrSnapshot, residue: &CreateResidue) -> bool {
        if residue.child_tab {
            return snapshot.child_close_safe(&residue.pane_id, &residue.label);
        }
        single_pane(snapshot, &residue.pane_id, |workspace| {
            workspace.label == residue.label
                && residue
                    .token
                    .as_deref()
                    .is_none_or(|token| workspace.launch_token() == Some(token))
        })
    }

    /// Exactly one matching workspace has a single tab and pane, and contains the named pane.
    pub(super) fn single_pane(
        snapshot: &HerdrSnapshot,
        pane_id: &str,
        owns: impl Fn(&HerdrWorkspace) -> bool,
    ) -> bool {
        let Some(workspaces) = &snapshot.workspaces else {
            return false;
        };
        let mut matching = workspaces.iter().filter(|workspace| owns(workspace));
        let Some(workspace) = matching.next() else {
            return false;
        };
        matching.next().is_none()
            && workspace.pane_count == 1
            && workspace.tab_count == 1
            && snapshot
                .panes
                .iter()
                .any(|pane| pane.pane_id == pane_id && pane.workspace_id == workspace.workspace_id)
    }
}
