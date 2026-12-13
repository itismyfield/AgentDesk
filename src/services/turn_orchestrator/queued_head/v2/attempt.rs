use super::super::v2_types::refusal::{OwnerError, Refusal, Tag};
use super::*;
use crate::domain::session_identity::PaneEpoch;
use std::collections::HashMap;
use std::sync::{
    Arc, Mutex, OnceLock, Weak,
    atomic::{AtomicBool, Ordering},
};

impl AttemptRef {
    pub(super) fn matches(&self, input: &InputAttempt) -> bool {
        self.identity == input.identity && input.attempt.as_ref() == Some(&self.attempt)
    }
}

pub struct WriterLease(Vec<Arc<AtomicBool>>);
impl Drop for WriterLease {
    fn drop(&mut self) {
        for slot in &self.0 {
            slot.store(false, Ordering::Release);
        }
    }
}

/// Neither permit nor writer lease is clonable. Moving the logical head never drops this lease.
pub struct EffectPermit {
    key: AttemptRef,
    lease: WriterLease,
}

impl EffectPermit {
    pub fn consume(self, key: &AttemptRef) -> Result<WriterLease, String> {
        if self.key != *key {
            return Err("stale effect permit".into());
        }
        Ok(self.lease)
    }
}

fn writer(target: &TargetIdentity) -> Result<WriterLease, OwnerError> {
    // Execution nonce and queue namespace do not separate writes to the same logical owner.
    let name = serde_json::to_string(&(&target.host, &target.owner, &target.root))
        .map_err(|error| error.to_string())?;
    writer_named(name)
}
fn writer_named(name: String) -> Result<WriterLease, OwnerError> {
    static WRITERS: OnceLock<Mutex<HashMap<String, Weak<AtomicBool>>>> = OnceLock::new();
    let mut writers = WRITERS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let slot = writers
        .get(&name)
        .and_then(Weak::upgrade)
        .unwrap_or_else(|| {
            let slot = Arc::new(AtomicBool::new(false));
            writers.insert(name, Arc::downgrade(&slot));
            slot
        });
    slot.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .map_err(|_| Refusal::unsent(Tag::PhysicalWriterBusy))?;
    Ok(WriterLease(vec![slot]))
}

fn writer_diagnostic(error: OwnerError) -> String {
    match error {
        OwnerError::Refused(refusal) => refusal.tag.as_str().into(),
        OwnerError::Operation(diagnostic) => diagnostic,
    }
}

impl Owner {
    pub fn active_attempt(&self) -> Result<AttemptRef, String> {
        let head = self
            .snapshot
            .head_injection
            .as_ref()
            .ok_or("no active head")?;
        Ok(AttemptRef {
            identity: head.identity.clone(),
            attempt: head.attempt.clone().ok_or("unnamed attempt")?,
        })
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn arm(&mut self, key: &AttemptRef, now: u64) -> Result<EffectPermit, String> {
        self.arm_phase(key, now, false).map_err(writer_diagnostic)
    }
    pub fn arm_bootstrap(&mut self, key: &AttemptRef, now: u64) -> Result<EffectPermit, String> {
        self.arm_bootstrap_typed(key, now)
            .map_err(writer_diagnostic)
    }
    pub fn arm_bootstrap_typed(
        &mut self,
        key: &AttemptRef,
        now: u64,
    ) -> Result<EffectPermit, OwnerError> {
        self.arm_phase(key, now, true)
    }
    fn arm_phase(
        &mut self,
        key: &AttemptRef,
        now: u64,
        bootstrap: bool,
    ) -> Result<EffectPermit, OwnerError> {
        let head = self
            .snapshot
            .head_injection
            .as_ref()
            .ok_or("no active head")?;
        if !key.matches(head) || head.phase != HeadPhase::Reserved {
            return Err("stale arm".into());
        }
        let lease = writer(&key.attempt.target)?;
        let mut next = self.snapshot.clone();
        let head = next
            .head_injection
            .as_mut()
            .ok_or("active head disappeared")?;
        head.phase = HeadPhase::MayHaveSent;
        head.confirmation_deadline_ms = (!bootstrap).then(|| now.saturating_add(30_000));
        head.payload_window = bootstrap.then_some(PayloadWindow::Bootstrap);
        head.routine_delivery = (bootstrap
            && self.routine_context(key).is_some_and(|context| {
                context[ROUTINE_DELIVERY_DEADLINE_FIELD].as_u64().is_some()
            }))
        .then_some(RoutineDelivery::AwaitingKey);
        self.commit(next)?;
        Ok(EffectPermit {
            key: key.clone(),
            lease,
        })
    }
}

impl Owner {
    /// Whether the head attempt `nonce` is still in its bootstrap window, which a modal may yet
    /// end unsent; no observer binds such an attempt.
    pub fn bootstrapping(&self, nonce: &str) -> bool {
        self.snapshot.head_injection.as_ref().is_some_and(|head| {
            head.attempt.as_ref().is_some_and(|a| a.nonce == nonce)
                && matches!(head.payload_window, Some(PayloadWindow::Bootstrap))
        })
    }

    pub fn payload_started(&mut self, key: &AttemptRef, now: u64) -> Result<(), String> {
        let head = self
            .snapshot
            .head_injection
            .as_ref()
            .ok_or("no active payload")?;
        if !key.matches(head) || head.phase != HeadPhase::MayHaveSent {
            return Err("stale payload attempt".into());
        }
        match head.payload_window {
            Some(PayloadWindow::Started { .. }) => return Ok(()),
            None if head.confirmation_deadline_ms.is_some() => return Ok(()),
            Some(PayloadWindow::Bootstrap) => {}
            None => return Err("unknown payload phase".into()),
        }
        // An approved first key may already have parked a draft; its payload is never refused.
        if self.first_key_approved.as_ref() != Some(key) && self.head_outlived_due(now) {
            self.due_refused = Some(key.clone());
            return Err("readiness_deadline".into());
        }
        if head.routine_delivery == Some(RoutineDelivery::AwaitingKey) {
            self.approve_routine_first_key(key, &|| now)?;
        }
        let mut next = self.snapshot.clone();
        let head = next
            .head_injection
            .as_mut()
            .ok_or("active payload disappeared")?;
        head.payload_window = Some(PayloadWindow::Started { at_ms: now });
        head.confirmation_deadline_ms = Some(now.saturating_add(30_000));
        self.commit(next)
    }
    pub fn bind_target(&mut self, key: &AttemptRef, epoch: PaneEpoch) -> Result<(), String> {
        if let Some(expected) = self
            .attempt_readiness_hold(key)
            .and_then(|hold| hold.cold_pane.as_ref())
            .and_then(|hold| hold.epoch.as_ref())
            && expected != &epoch
        {
            return Err("cold pane epoch changed".into());
        }
        let mut next = self.snapshot.clone();
        let input = next
            .head_injection
            .iter_mut()
            .chain(next.retained_inputs.iter_mut().map(|r| &mut r.input))
            .find(|h| key.matches(h))
            .ok_or("stale target attempt")?;
        if epoch.host != key.attempt.target.host
            || epoch.owner != key.attempt.target.owner
            || epoch.root != key.attempt.target.root
            || epoch.execution_nonce != key.attempt.target.execution_nonce
        {
            return Err("target epoch authority mismatch".into());
        }
        if let Some(old) = &input.resolved_target {
            return (old == &epoch)
                .then_some(())
                .ok_or("target epoch already bound".into());
        }
        input.resolved_target = Some(epoch);
        self.commit(next)
    }
    pub fn record_preparation_hold(
        &mut self,
        key: &AttemptRef,
        hold: serde_json::Value,
    ) -> Result<(), String> {
        let mut next = self.snapshot.clone();
        let input = next
            .head_injection
            .iter_mut()
            .chain(next.retained_inputs.iter_mut().map(|r| &mut r.input))
            .find(|h| key.matches(h))
            .ok_or("stale preparation hold")?;
        input.preparation_hold = Some(hold);
        self.commit(next)
    }
}

impl WriterLease {
    pub fn add_physical(&mut self, physical: String) -> Result<(), String> {
        self.add_physical_typed(physical).map_err(writer_diagnostic)
    }

    pub fn add_physical_typed(&mut self, physical: String) -> Result<(), OwnerError> {
        let mut physical = writer_named(format!("physical:{physical}"))?;
        self.0.append(&mut physical.0);
        Ok(())
    }
}
