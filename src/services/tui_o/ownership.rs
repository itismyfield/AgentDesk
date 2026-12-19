//! Gateway ownership as O admission sees it. Every lease transition and every O admission take
//! the same lock, so once a change lands no new POST is admitted under the old state.

use std::collections::HashMap;
#[cfg(any(test, feature = "test-support"))]
use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, TryLockError, TryLockResult};

use std::time::Instant;
use tokio::sync::watch;

pub mod execution;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GatewayOwnership {
    /// This process holds the gateway lease; `epoch` grows with every acquisition.
    Owned { epoch: u64 },
    /// A channel's PG execution owner; the local epoch is separate from its PG generation.
    ExecutionOwned { epoch: u64, generation: i64 },
    /// The lease connection failed and re-acquisition has not settled.
    Unknown,
    /// Never held, handed off, or released.
    Lost,
}

impl GatewayOwnership {
    pub fn epoch(self) -> Option<u64> {
        match self {
            Self::Owned { epoch } | Self::ExecutionOwned { epoch, .. } => Some(epoch),
            Self::Unknown | Self::Lost => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GatewayTransitionError {
    Retired,
    Expired,
}

pub enum GatewayTransition {
    Grant(Option<u64>, u64, Option<Instant>),
    Refresh(u64, Option<Instant>),
    Suspend(u64),
    Close(u64),
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct GatewayObservation {
    ownership: GatewayOwnership,
    deadline: Option<Instant>,
}

impl Default for GatewayObservation {
    fn default() -> Self {
        Self {
            ownership: GatewayOwnership::Lost,
            deadline: None,
        }
    }
}

impl GatewayObservation {
    fn current(self) -> GatewayOwnership {
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            GatewayOwnership::Unknown
        } else {
            self.ownership
        }
    }

    pub(crate) fn epoch(self) -> Option<u64> {
        self.current().epoch()
    }
}

struct GateState {
    observed: GatewayObservation,
    last_epoch: u64,
    gateway_run: Option<u64>,
    execution_generation: Option<i64>,
    /// Set by `close`; a re-acquisition by the closed lease task cannot reopen admission.
    closed: bool,
}

pub struct OwnershipGate {
    state: Mutex<GateState>,
    tx: watch::Sender<GatewayObservation>,
}

impl Default for OwnershipGate {
    fn default() -> Self {
        let observed = GatewayObservation::default();
        let state = Mutex::new(GateState {
            observed,
            last_epoch: 0,
            gateway_run: None,
            execution_generation: None,
            closed: false,
        });
        Self {
            state,
            tx: watch::Sender::new(observed),
        }
    }
}

impl OwnershipGate {
    fn for_execution(generation: i64) -> Self {
        let gate = Self::default();
        gate.locked().execution_generation = Some(generation);
        gate.acquired();
        gate
    }
    fn locked(&self) -> MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(&self, state: &mut GateState, ownership: GatewayOwnership, deadline: Option<Instant>) {
        state.observed = GatewayObservation {
            ownership,
            deadline,
        };
        self.tx.send_replace(state.observed);
    }

    pub fn apply_gateway(
        &self,
        transition: GatewayTransition,
    ) -> Result<(), GatewayTransitionError> {
        use GatewayTransitionError::{Expired, Retired};
        let mut state = self.locked();
        match transition {
            GatewayTransition::Grant(previous, epoch, deadline) => {
                if epoch <= state.last_epoch
                    || previous.is_some_and(|expected| {
                        state.closed
                            || state.gateway_run.is_none()
                            || state.last_epoch != expected
                            || state.observed.ownership != GatewayOwnership::Unknown
                    })
                {
                    return Err(Retired);
                }
                if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                    return Err(Expired);
                }
                if previous.is_none() {
                    state.closed = false;
                    state.gateway_run = Some(epoch);
                }
                state.last_epoch = epoch;
                self.set(&mut state, GatewayOwnership::Owned { epoch }, deadline);
            }
            GatewayTransition::Refresh(epoch, deadline) => {
                if state.gateway_run.is_none()
                    || state.closed
                    || state.observed.epoch() != Some(epoch)
                {
                    return Err(Retired);
                }
                let deadline = match (state.observed.deadline, deadline) {
                    (Some(current), Some(renewed)) => Some(current.max(renewed)),
                    (None, None) => None,
                    _ => return Err(Retired),
                };
                state.observed.deadline = deadline;
                self.tx.send_if_modified(|current| {
                    current.deadline = deadline;
                    false
                });
            }
            GatewayTransition::Suspend(epoch) => {
                if state.gateway_run.is_none() || state.closed || state.last_epoch != epoch {
                    return Err(Retired);
                }
                self.set(&mut state, GatewayOwnership::Unknown, None);
            }
            GatewayTransition::Close(run) => {
                if state.closed || state.gateway_run != Some(run) {
                    return Err(Retired);
                }
                state.closed = true;
                self.set(&mut state, GatewayOwnership::Lost, None);
            }
        }
        Ok(())
    }

    pub fn finish_gateway(&self, run: u64, finish: impl FnOnce()) {
        let mut state = self.locked();
        if state.gateway_run == Some(run) {
            if !state.closed {
                state.closed = true;
                self.set(&mut state, GatewayOwnership::Lost, None);
            }
            finish();
        }
    }

    pub fn current(&self) -> GatewayOwnership {
        self.locked().observed.current()
    }

    /// [`Self::current`] without waiting: a held lock is `WouldBlock`, a poisoned one `Poisoned`.
    pub fn try_current(&self) -> TryLockResult<GatewayOwnership> {
        match self.state.try_lock() {
            Ok(state) => Ok(state.observed.current()),
            Err(TryLockError::WouldBlock) => Err(TryLockError::WouldBlock),
            Err(TryLockError::Poisoned(state)) => Err(TryLockError::Poisoned(PoisonError::new(
                state.into_inner().observed.current(),
            ))),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn locked_for_test(&self) -> bool {
        matches!(
            self.state.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        )
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<GatewayObservation> {
        self.tx.subscribe()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn gateway_change_for_test(
        &self,
    ) -> impl Future<Output = Result<(), watch::error::RecvError>> {
        let mut updates = self.subscribe();
        async move { updates.changed().await }
    }

    /// A new lease task was granted the lease; returns the new epoch.
    pub fn acquired(&self) -> u64 {
        let mut state = self.locked();
        state.closed = false;
        state.gateway_run = None;
        self.own(&mut state)
    }

    /// The running lease task won the lease back; `None` once `close` has retired that task.
    pub fn reacquired(&self) -> Option<u64> {
        let mut state = self.locked();
        (!state.closed && state.gateway_run.is_none()).then(|| self.own(&mut state))
    }

    fn own(&self, state: &mut GateState) -> u64 {
        state.last_epoch = state
            .last_epoch
            .checked_add(1)
            .expect("ownership epoch exhausted");
        let epoch = state.last_epoch;
        let ownership = match state.execution_generation {
            Some(generation) => GatewayOwnership::ExecutionOwned { epoch, generation },
            None => GatewayOwnership::Owned { epoch },
        };
        self.set(state, ownership, None);
        epoch
    }

    /// The lease connection failed; admission closes before any re-acquisition attempt.
    pub(crate) fn uncertain(&self) {
        let mut state = self.locked();
        if state.gateway_run.is_none() && state.observed.ownership != GatewayOwnership::Lost {
            self.set(&mut state, GatewayOwnership::Unknown, None);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn uncertain_for_test(&self) {
        self.uncertain();
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn lost(&self) {
        let mut state = self.locked();
        self.set(&mut state, GatewayOwnership::Lost, None);
    }

    /// The lease is being released for good: `Lost` until the next `acquired`.
    pub fn close(&self) {
        let mut state = self.locked();
        state.closed = true;
        self.set(&mut state, GatewayOwnership::Lost, None);
    }

    pub(crate) async fn execution_retired(&self) {
        let mut updates = self.subscribe();
        loop {
            let retired = {
                let state = self.locked();
                state.execution_generation.is_some() && state.closed
            };
            if retired {
                return;
            }
            if updates.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }

    /// Runs `hand_off` under the gate lock only while `Owned`; it must hand the request to the
    /// HTTP client without awaiting, so a transition never waits on a response.
    pub fn admit<T>(&self, hand_off: impl FnOnce(u64) -> T) -> Option<T> {
        let state = self.locked();
        state.observed.epoch().map(hand_off)
    }
}

static GATES: LazyLock<Mutex<HashMap<String, Arc<OwnershipGate>>>> = LazyLock::new(Mutex::default);

/// The process-wide gate of one provider's gateway lease.
pub fn gate(provider: &str) -> Arc<OwnershipGate> {
    let mut gates = GATES.lock().unwrap_or_else(PoisonError::into_inner);
    Arc::clone(gates.entry(provider.to_string()).or_default())
}

pub fn try_registered_gate(provider: &str) -> Option<Arc<OwnershipGate>> {
    GATES.try_lock().ok()?.get(provider).cloned()
}

/// Every normal lease release goes through here: the gate closes before the unlock or drop runs.
#[cfg(any(test, feature = "test-support"))]
pub async fn release_gateway<F: Future>(gate: &OwnershipGate, release: F) -> F::Output {
    gate.close();
    release.await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn release_records_lost_before_the_release_runs() {
        let gate = gate("ownership-release-test");
        gate.acquired();
        let seen = release_gateway(&gate, async { gate.current() }).await;
        assert_eq!(seen, GatewayOwnership::Lost);
    }

    #[test]
    fn gateway_epoch_fences_a_delayed_heartbeat_reopen_and_release() {
        use std::time::Duration;
        let gate = OwnershipGate::default();
        let first = 1;
        let deadline = Instant::now() + Duration::from_secs(10);
        assert!(
            gate.apply_gateway(GatewayTransition::Grant(None, first, Some(deadline)))
                .is_ok()
        );
        assert!(
            gate.apply_gateway(GatewayTransition::Refresh(first, Some(deadline)))
                .is_ok()
        );
        assert_eq!(gate.admit(|epoch| epoch), Some(first));
        assert!(
            gate.apply_gateway(GatewayTransition::Suspend(first))
                .is_ok()
        );
        assert_eq!(
            gate.apply_gateway(GatewayTransition::Grant(Some(first), 2, Some(deadline))),
            Ok(())
        );
        assert!(
            gate.apply_gateway(GatewayTransition::Refresh(first, Some(deadline)))
                .is_err()
        );
        assert!(
            gate.apply_gateway(GatewayTransition::Suspend(first))
                .is_err()
        );
        assert_eq!(gate.admit(|epoch| epoch), Some(2));
        assert!(
            gate.apply_gateway(GatewayTransition::Grant(None, 3, Some(deadline)))
                .is_ok()
        );
        assert!(gate.apply_gateway(GatewayTransition::Close(first)).is_err());
        assert_eq!(
            gate.apply_gateway(GatewayTransition::Grant(Some(first), 4, Some(deadline))),
            Err(GatewayTransitionError::Retired)
        );
        assert_eq!(gate.subscribe().borrow().epoch(), Some(3));
        assert!(gate.apply_gateway(GatewayTransition::Close(3)).is_ok());
        assert_eq!(gate.current(), GatewayOwnership::Lost);
    }

    #[test]
    fn gateway_heartbeat_deadline_is_checked_on_the_admission_and_watch_paths() {
        use std::time::Duration;
        let gate = OwnershipGate::default();
        assert!(
            gate.apply_gateway(GatewayTransition::Grant(
                None,
                1,
                Some(Instant::now() + Duration::from_secs(10))
            ))
            .is_ok()
        );
        gate.set(
            &mut gate.locked(),
            GatewayOwnership::Owned { epoch: 1 },
            Some(Instant::now()),
        );
        assert_eq!(gate.admit(|epoch| epoch), None);
        assert_eq!(gate.subscribe().borrow().epoch(), None);
        assert!(
            gate.apply_gateway(GatewayTransition::Refresh(1, None))
                .is_err()
        );
        assert!(gate.apply_gateway(GatewayTransition::Suspend(1)).is_ok());
        assert_eq!(
            gate.apply_gateway(GatewayTransition::Grant(Some(1), 2, Some(Instant::now()))),
            Err(GatewayTransitionError::Expired)
        );
        assert_eq!(gate.current(), GatewayOwnership::Unknown);
        assert_eq!(gate.subscribe().borrow().epoch(), None);
        assert_eq!(
            gate.apply_gateway(GatewayTransition::Grant(Some(1), 3, None)),
            Ok(())
        );
        assert_eq!(gate.admit(|epoch| epoch), Some(3));
    }
}
