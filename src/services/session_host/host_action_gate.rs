#[cfg(unix)]
pub mod hold_bound_capture;

mod closing;
#[cfg(any(test, feature = "test-support"))]
pub use closing::shut_execution_for_test;
pub use closing::{execution_closing, execution_detached};

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedState, ProcessStamp,
};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostedGateRefusal {
    NoStoredExecution,
    MutationBusy,
    ExecutionClosing,
    ExternalOwned,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneReading {
    Missing,
    Unreadable(String),
    Present {
        root: ProcessStamp,
        provider: PaneProvider,
    },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneProvider {
    Execution(ProcessStamp),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mutation {
    Input,
    Cancel(Duration),
    Terminate,
}

pub(super) const CORE_MUTATION_WAIT: Duration = Duration::from_secs(15);
#[derive(Default)]
struct ExecutionFence {
    state: Mutex<(Option<Mutation>, bool)>,
    released: Condvar,
    detached: AtomicBool,
}

pub(super) type PermitResult = Result<MutationPermit, HostedGateRefusal>;

pub(super) struct MutationPermit {
    fence: Arc<ExecutionFence>,
}
impl Drop for MutationPermit {
    fn drop(&mut self) {
        self.fence
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .0 = None;
        self.fence.released.notify_all();
    }
}

type FenceKey = (String, String, String, String, String, String);

fn execution_fences() -> &'static Mutex<HashMap<FenceKey, Arc<ExecutionFence>>> {
    static FENCES: OnceLock<Mutex<HashMap<FenceKey, Arc<ExecutionFence>>>> = OnceLock::new();
    FENCES.get_or_init(Default::default)
}

fn fence_at(key: FenceKey) -> Arc<ExecutionFence> {
    execution_fences()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(key)
        .or_default()
        .clone()
}

pub fn restore_execution_fence(stored: &HostedExecution) -> bool {
    stored_fence(stored).is_some()
}

pub fn close_execution_fence(
    stored: &HostedExecution,
) -> Result<TerminationFence, HostedGateRefusal> {
    stored_fence(stored)
        .ok_or(HostedGateRefusal::NoStoredExecution)?
        .exclude_termination()
}

fn stored_fence(stored: &HostedExecution) -> Option<Arc<ExecutionFence>> {
    let (location, expected) = (stored.location.as_ref()?, stored.expected.as_ref()?);
    if !matches!(stored.state, HostedState::Bound)
        || expected.binding_nonce != stored.execution_nonce
    {
        return None;
    }
    Some(recorded_fence(location, &stored.execution_nonce))
}

fn recorded_fence(location: &HostedLocation, nonce: &str) -> Arc<ExecutionFence> {
    fence_at((
        location.execution_node.clone(),
        location.endpoint_config_key.clone(),
        std::path::Path::new(&location.socket_addr)
            .to_string_lossy()
            .into_owned(),
        location.named_session.clone(),
        location.pane_id.clone(),
        nonce.to_string(),
    ))
}

pub fn close_direct(record: &HostedExecution) -> Result<TerminationFence, HostedGateRefusal> {
    if !record.direct || record.external().is_some() || !record.is_consistent() {
        return Err(HostedGateRefusal::NoStoredExecution);
    }
    let owner = &record.owner;
    fence_at((
        owner.owner_node.clone(),
        owner.discord_token_hash.clone(),
        String::new(),
        owner.logical_key.clone(),
        owner.channel_id.clone(),
        record.execution_nonce.clone(),
    ))
    .exclude_termination()
}

pub fn close_recorded(
    location: &HostedLocation,
    nonce: &str,
) -> Result<TerminationFence, HostedGateRefusal> {
    recorded_fence(location, nonce).exclude_termination()
}

pub(super) fn admit_recorded(at: &HostedLocation, nonce: &str, kind: Mutation) -> PermitResult {
    recorded_fence(at, nonce).acquire(kind)
}

impl ExecutionFence {
    fn acquire(self: &Arc<Self>, mutation: Mutation) -> PermitResult {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Mutation::Cancel(wait) = mutation {
            let input_active =
                |s: &mut (Option<Mutation>, bool)| s.0 == Some(Mutation::Input) && !s.1;
            let released = self.released.wait_timeout_while(state, wait, input_active);
            state = released.unwrap_or_else(PoisonError::into_inner).0;
        }
        if state.0.is_some() {
            return Err(HostedGateRefusal::MutationBusy);
        }
        if state.1 && mutation != Mutation::Terminate {
            return Err(HostedGateRefusal::ExecutionClosing);
        }
        state.0 = Some(mutation);
        Ok(MutationPermit {
            fence: self.clone(),
        })
    }

    fn exclude_termination(self: &Arc<Self>) -> Result<TerminationFence, HostedGateRefusal> {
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
) -> Result<R, HostedGateRefusal> {
    let fences = execution_fences()
        .try_lock()
        .map_err(|_| HostedGateRefusal::NoStoredExecution)?;
    let mut candidates = fences
        .iter()
        .filter(|((node, key, socket, session, _, execution), _)| {
            node == &endpoint.execution_node
                && key == &endpoint.key
                && std::path::Path::new(socket) == endpoint.socket_path
                && session == &endpoint.session_name
                && execution == nonce
        });
    let fence = candidates
        .next()
        .map(|(_, fence)| fence.clone())
        .ok_or(HostedGateRefusal::NoStoredExecution)?;
    if candidates.next().is_some() {
        return Err(HostedGateRefusal::NoStoredExecution);
    }
    drop(fences);
    let state = fence.state.try_lock().map_err(|error| match error {
        std::sync::TryLockError::WouldBlock => HostedGateRefusal::MutationBusy,
        std::sync::TryLockError::Poisoned(_) => HostedGateRefusal::NoStoredExecution,
    })?;
    if state.1 {
        return Err(HostedGateRefusal::ExecutionClosing);
    }
    if state.0.is_some() {
        return Err(HostedGateRefusal::MutationBusy);
    }
    let result = start();
    drop(state);
    Ok(result)
}

pub struct TerminationFence(MutationPermit, bool);
impl TerminationFence {
    pub fn reopen(&self) {
        self.0
            .fence
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .1 = self.1;
    }
}
