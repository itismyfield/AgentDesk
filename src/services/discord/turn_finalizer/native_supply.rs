//! Source evidence creates a result; live or restored custody alone grants its cleanup rights.
use super::*;
use crate::services::session_host::with_tmux_source_authority;
use crate::services::tui_input::human_frame::history::v2::{
    Registry,
    native::{NativeRegistryStamp, Outcome, Ticket},
};
use crate::services::tui_o::writer::{
    actor::native_input::{EvidencePort, NativePort, Snapshot, WorkSample, WorkStamp},
    binding::{BindingEvents, BindingRecord, BindingTarget},
    input_facts::native::Observation,
    input_notices::NoticeOrigin,
};
use std::sync::Mutex;
#[path = "native_abstain.rs"]
pub(in crate::services::discord::turn_finalizer) mod native_abstain;
#[path = "native_completion.rs"]
pub mod native_completion;
#[path = "native_resubmit.rs"]
pub(super) mod native_resubmit;
#[path = "native_terminal.rs"]
pub mod native_terminal;
#[path = "native_binding.rs"]
pub(in crate::services::discord) mod source_binding;

pub(in crate::services::discord::turn_finalizer) type Custody = (
    Vec<Arc<NativePrepared>>,
    Vec<Arc<super::super::native_prepare::RestoredInput>>,
);
#[derive(Clone)]
enum Job {
    Abstain(Box<native_abstain::Work>),
    Live(Box<NativeCleanup>, Registry),
    Boot(
        Box<super::super::native_prepare::RestoredInput>,
        Registry,
        Option<Box<BootProof>>,
    ),
}
#[derive(Clone)]
struct BootProof {
    outcome: Outcome,
    fingerprint: String,
    devices: Vec<u64>,
    fence: SourceFence,
    /// The history revision at which this same proof was refused, and why; the refusal holds until
    /// the history changes.
    refused: Option<(u64, String)>,
}
impl BootProof {
    fn same_record(&self, other: &Self) -> bool {
        self.outcome == other.outcome
            && self.fingerprint == other.fingerprint
            && self.devices == other.devices
    }
}
struct Port {
    channel: u64,
    shared: Arc<SharedData>,
    bindings: Arc<dyn BindingEvents>,
    registry: Option<Registry>,
    registry_seen: Mutex<Option<NativeRegistryStamp>>,
    pending: Mutex<HashMap<String, Job>>,
    retried: native_resubmit::Seen,
    offered: native_resubmit::Seen,
    retry_at: Mutex<Option<tokio::time::Instant>>,
}

pub fn port(channel: u64, shared: Arc<SharedData>, bindings: Arc<dyn BindingEvents>) -> NativePort {
    NativePort {
        inner: Arc::new(Port {
            channel,
            shared,
            bindings,
            registry: Registry::runtime().ok(),
            registry_seen: Mutex::default(),
            pending: Mutex::new(HashMap::new()),
            retried: Default::default(),
            offered: Default::default(),
            retry_at: Mutex::default(),
        }),
    }
}

#[derive(Clone)]
pub(super) struct SourceFence {
    channel: u64,
    bindings: Arc<dyn BindingEvents>,
    origin: NoticeOrigin,
    #[cfg(any(test, feature = "test-support"))]
    binding_root: Option<std::path::PathBuf>,
}

impl SourceFence {
    pub(super) fn commit<T>(&self, write: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        #[cfg(any(test, feature = "test-support"))]
        let _root = source_binding::BindingRoot::enter(self.binding_root.as_deref());
        with_tmux_source_authority(&self.origin.logical_session, |_| {
            check_origin(self.bindings.as_ref(), self.channel, &self.origin)?;
            write()
        })
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static RECEIPT_SUBMISSIONS: std::cell::RefCell<Vec<Result<(), String>>> = const { std::cell::RefCell::new(Vec::new()) };
    pub static BOOT_RECORDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn input_id(namespace: &str, ticket: &Ticket) -> Result<String, String> {
    serde_json::to_string(&(namespace, &ticket.key)).map_err(|e| e.to_string())
}

impl Port {
    async fn custody(&self) -> Result<Custody, String> {
        let (ack, rx) = oneshot::channel();
        self.shared
            .turn_finalizer
            .tx
            .send(FinalizeMsg::NativeInputs {
                channel: ChannelId::new(self.channel),
                ack,
            })
            .map_err(|_| "native custody actor unavailable")?;
        rx.await
            .map_err(|_| "native custody acknowledgement lost".into())
    }
    fn retry_on_poll(&self) {
        let soon =
            tokio::time::Instant::now() + crate::services::tui_o::writer::actor::POLL_INTERVAL;
        let mut retry = self.retry_at.lock().unwrap_or_else(|e| e.into_inner());
        *retry = Some(retry.map_or(soon, |at| at.min(soon)));
    }

    fn origin(&self, origin: &NoticeOrigin) -> Result<(), String> {
        check_origin(self.bindings.as_ref(), self.channel, origin)
    }

    fn fence(&self, origin: NoticeOrigin) -> SourceFence {
        SourceFence {
            channel: self.channel,
            bindings: self.bindings.clone(),
            origin,
            #[cfg(any(test, feature = "test-support"))]
            binding_root: crate::services::tui_prompt_dedupe::binding_events::test_root(),
        }
    }
}

fn check_origin(
    bindings: &dyn BindingEvents,
    channel: u64,
    origin: &NoticeOrigin,
) -> Result<(), String> {
    let index = bindings.native_bindings(channel)?;
    let event = index
        .at(origin.binding_seq)
        .ok_or("native binding missing")?;
    let source = match &event.record {
        BindingRecord::Bound {
            new: BindingTarget::Source(source),
            ..
        } => Some(source),
        BindingRecord::Bound {
            new: BindingTarget::Pending { .. },
            ..
        } => index.first_resolution(event.seq),
        _ => None,
    };
    if event.channel_id != channel
        || event.provider != crate::services::tui_o::shadow::ShadowProvider::Claude
        || event.tmux_session != origin.logical_session
        || event.execution_nonce != origin.execution_nonce
        || origin.binding_seq == 0
        || origin.execution_nonce.is_empty()
        || source != Some(&origin.record.source)
    {
        return Err("native source binding superseded".into());
    }
    if index
        .refreshed_after(
            &origin.logical_session,
            &origin.record.source,
            origin.binding_seq,
        )
        .is_some_and(|new| new != &origin.record.source)
    {
        return Err("native source refresh superseded the proof".into());
    }
    Ok(())
}

fn receipt_registry(
    (live, boot): &Custody,
    namespace: &str,
    runtime: impl FnOnce() -> Option<Registry>,
) -> Option<Registry> {
    live.iter()
        .find(|p| p.namespace == namespace)
        .map(|p| p.history.clone())
        .or_else(|| {
            boot.iter()
                .any(|p| p.identity().0 == namespace)
                .then(runtime)
                .flatten()
        })
}

impl Port {
    async fn changed_snapshot(
        &self,
        origin: NoticeOrigin,
        known: Option<&[u64]>,
        check_receipt: bool,
    ) -> Result<Option<Snapshot>, String> {
        let custody = self.custody().await?;
        let (histories, boot) = native_resubmit::registries_of(&custody.0, !custody.1.is_empty())?;
        if let Some(known) = known.filter(|known| known.len() == histories.len()) {
            let mut same = true;
            for (history, known) in histories.iter().zip(known) {
                if history.native_classification_revision_for_channel(self.channel)? != *known {
                    same = false;
                    break;
                }
            }
            if same {
                return Ok(None);
            }
        }
        self.origin(&origin)?;
        let receipt = check_receipt
            .then(|| self.offered.receipt_probe(&origin.record.source))
            .flatten();
        let receipt = receipt.and_then(|memo| {
            receipt_registry(&custody, memo.receipt.identity().0, || boot)
                .map(|history| (memo, history))
        });
        let mut snapshot = Snapshot {
            generation: self.shared.restart.current_generation,
            registrations: Vec::new(),
            registry_revisions: Vec::with_capacity(histories.len()),
            receipt_decision: None,
            has_open_barrier: false,
        };
        for history in histories {
            let receipt = receipt
                .as_ref()
                .filter(|(_, owner)| owner.same_control_registry(&history))
                .map(|(memo, _)| memo);
            let viewed = history
                .native_classification_with_receipt(self.channel, receipt.map(|r| r.probe()))?;
            snapshot.registry_revisions.push(viewed.revision);
            if let Some(receipt) = receipt.filter(|_| viewed.receipt_checked) {
                snapshot.receipt_decision = Some(receipt.clone());
            }
            snapshot.registrations.extend(viewed.registrations);
            snapshot.has_open_barrier |= viewed.has_open_barrier;
        }
        Ok(Some(snapshot))
    }

    fn saved_live(&self, input: &NativePrepared) -> Result<Option<Job>, String> {
        if input.key.generation != self.shared.restart.current_generation {
            return Ok(None);
        }
        let ticket = input.bound_ticket(&input.history)?;
        let record = input
            .history
            .native_boot_record(&input.namespace, &ticket)?;
        let Some(outcome) = &record.settlement.outcome else {
            return Ok(None);
        };
        if record.settlement.cleanup_complete || outcome.extra.get("native_proof").is_none() {
            return Ok(None);
        }
        super::super::native_prepare::validate_saved_record(&record)?;
        let evidence = serde_json::from_value(outcome.extra["native_proof"].clone())
            .map_err(|e| e.to_string())?;
        let cleanup = input.actor.as_ref().map(|actor| (input.key, actor.clone()));
        let admission = NativeAdmission {
            evidence,
            registrations_fingerprint: String::new(),
            devices: Vec::new(),
            cleanup,
        };
        let work =
            NativeCleanup::capture(admission, input.row_witness.clone(), input.started_before)?;
        Ok(Some(Job::Live(Box::new(work), input.history.clone())))
    }
    async fn durable(history: Registry, namespace: String, ticket: Ticket) -> Result<(), String> {
        tokio::task::spawn_blocking(move || {
            history
                .try_native_settlement(&namespace, &ticket)
                .map(|_| ())
        })
        .await
        .map_err(|e| e.to_string())?
    }
    async fn receipt_input(
        &self,
        observed: Observation,
        current: Observation,
        origin: NoticeOrigin,
    ) -> Result<(), String> {
        self.origin(&origin)?;
        if observed != current
            || current.binding.channel_id != self.channel
            || current.binding.source != origin.record.source
            || current.binding_seq != origin.binding_seq
            || current.generation != self.shared.restart.current_generation
        {
            return Err("native receipt observation superseded".into());
        }
        let receipt = current
            .receipts
            .first()
            .ok_or("native receipt offer missing")?
            .clone();
        let (namespace, ticket) = receipt.identity();
        let source = ticket
            .source
            .as_ref()
            .ok_or("native receipt source missing")?;
        check_target(&source.target, &origin)?;
        if !ticket.matches_binding(&current.binding, &current.devices) {
            return Err("native receipt source differs".into());
        }
        let custody = self.custody().await?;
        let history = receipt_registry(&custody, namespace, || Registry::runtime().ok())
            .ok_or("native receipt domain custody missing")?;
        let fence = self.fence(origin.clone());
        let (result, decision) = tokio::task::spawn_blocking(move || {
            let mut decision = None;
            let result = fence.commit(|| {
                let (namespace, ticket) = receipt.identity();
                let (kind, row, range, hash) = receipt.record();
                history.try_scoped_native_receipt(
                    namespace,
                    ticket,
                    (kind, row, range, current.through, hash),
                    (&current.registrations_fingerprint, &current.devices),
                    &mut decision,
                )
            });
            (result, decision)
        })
        .await
        .map_err(|e| e.to_string())?;
        #[cfg(any(test, feature = "test-support"))]
        RECEIPT_SUBMISSIONS.with_borrow_mut(|calls| calls.push(result.clone()));
        if let Some(decision) = decision {
            self.offered
                .record_receipt(observed, origin, decision, &custody);
        }
        result
    }
    async fn submit(&self, id: &str, job: Job) -> Result<bool, String> {
        let done = match job {
            Job::Abstain(_) => return Ok(false),
            Job::Live(work, history) => {
                let e = &work.admission.evidence;
                let settlement = history.native_settlement(&e.namespace, &e.ticket)?;
                if settlement.outcome.is_none() {
                    Self::durable(history.clone(), e.namespace.clone(), e.ticket.clone()).await?;
                }
                if settlement
                    .outcome
                    .as_ref()
                    .is_some_and(|o| work.outcome().as_ref() != Ok(o))
                {
                    true
                } else {
                    self.shared
                        .turn_finalizer
                        .submit_native(*work, history, self.shared.clone())
                        .await?
                }
            }
            Job::Boot(input, history, proof) => {
                let (namespace, ticket) = input.identity();
                if let Some(proof) = proof
                    && history
                        .native_settlement(namespace, ticket)?
                        .outcome
                        .is_none()
                {
                    let revision =
                        history.native_classification_revision_for_channel(self.channel)?;
                    if let Some((seen, error)) = &proof.refused
                        && *seen == revision
                    {
                        return Err(error.clone());
                    }
                    Self::durable(history.clone(), namespace.into(), ticket.clone()).await?;
                    let mut refused = None;
                    proof
                        .fence
                        .commit(|| {
                            #[cfg(any(test, feature = "test-support"))]
                            BOOT_RECORDS.with(|n| n.set(n.get() + 1));
                            history
                                .record_scoped_native_outcome_at_stamp(
                                    namespace,
                                    ticket,
                                    &proof.outcome,
                                    (&proof.fingerprint, &proof.devices),
                                )
                                .inspect_err(|error| {
                                    if !Registry::is_native_publication_unconfirmed(error)
                                        && !Registry::is_native_control_busy(error)
                                    {
                                        refused = Some(error.clone());
                                    }
                                })
                        })
                        .inspect_err(|_| {
                            if let Some(error) = refused.take() {
                                self.refuse(id, &proof, revision, error);
                            }
                        })?;
                }
                input.settle_saved(&self.shared).await?
            }
        };
        if done {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(id);
        }
        Ok(done)
    }
    /// Keeps a refused record on its pending job so later cycles skip it until the history moves.
    fn refuse(&self, id: &str, proof: &BootProof, revision: u64, error: String) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let Some(Job::Boot(_, _, Some(kept))) = pending.get_mut(id) else {
            return;
        };
        if !kept.same_record(proof) {
            return;
        }
        if kept.refused.as_ref().is_none_or(|(_, e)| *e != error) {
            tracing::info!(id, %error, "native boot record refused");
        }
        kept.refused = Some((revision, error));
    }
    async fn abstain(
        &self,
        observed: Observation,
        current: Observation,
        proofs: (
            Vec<crate::services::tui_o::writer::input_facts::native::Barrier>,
            Vec<crate::services::tui_o::writer::input_facts::native::Barrier>,
        ),
        idle: bool,
        origin: NoticeOrigin,
    ) -> Result<(), String> {
        self.origin(&origin)?;
        if observed != current
            || proofs.0 != proofs.1
            || current.binding.channel_id != self.channel
            || current.binding.source != origin.record.source
            || current.binding_seq != origin.binding_seq
            || current.generation != self.shared.restart.current_generation
        {
            return Err("abstain observation superseded".into());
        }
        let (live, boot) = self.custody().await?;
        for proof in &proofs.0 {
            let source = proof
                .ticket
                .source
                .as_ref()
                .ok_or("abstain source missing")?;
            check_target(&source.target, &origin)?;
            if !proof
                .ticket
                .matches_binding(&current.binding, &current.devices)
                || proof.through != current.through
            {
                return Err("abstain source mismatch".into());
            }
            let history = live
                .iter()
                .find(|p| p.namespace == proof.namespace && p.ticket.key == proof.ticket.key)
                .map(|p| p.history.clone())
                .or_else(|| {
                    boot.iter()
                        .find(|p| {
                            let (ns, t) = p.identity();
                            ns == proof.namespace && t.key == proof.ticket.key
                        })
                        .and_then(|_| Registry::runtime().ok())
                })
                .ok_or("abstain custody missing")?;
            if history
                .native_settlement(&proof.namespace, &proof.ticket)?
                .barrier(&proof.namespace)?
                .is_none()
            {
                Self::durable(
                    history.clone(),
                    proof.namespace.clone(),
                    proof.ticket.clone(),
                )
                .await?;
            }
            self.fence(origin.clone())
                .commit(|| history.record_scoped_native_barrier(proof, &current.devices))?;
        }
        if !idle {
            return Ok(());
        }
        let index = self.bindings.native_bindings(self.channel)?;
        if index.latest().is_none_or(|e| e.seq != origin.binding_seq) {
            return Err("abstain current binding changed".into());
        }
        for input in live {
            let ticket = input.bound_ticket(&input.history)?;
            let saved = input.history.native_settlement(&input.namespace, &ticket)?;
            if saved.outcome.is_some() || saved.barrier(&input.namespace)?.is_none() {
                continue;
            }
            let id = input_id(&input.namespace, &ticket)?;
            let retained = self
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&id)
                .cloned();
            let work = match retained {
                Some(Job::Abstain(work)) => *work,
                _ => native_abstain::Work::capture(Arc::unwrap_or_clone(input), &self.shared)?,
            };
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id.clone(), Job::Abstain(Box::new(work.clone())));
            self.retry_on_poll();
            if work.drive(&self.shared).await? {
                self.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
            }
        }
        if !boot.is_empty() {
            let history = Registry::runtime()?;
            for input in boot {
                let input = input.refreshed(&history)?;
                let (ns, ticket) = input.identity();
                let saved = history.native_settlement(ns, ticket)?;
                if saved.outcome.is_none() && saved.barrier(ns)?.is_some() && !input.settled {
                    input.abstain_idle(&self.shared, &history).await?;
                }
            }
        }
        Ok(())
    }

    async fn offer_input(
        &self,
        observed: Observation,
        current: Observation,
        index: usize,
        origin: NoticeOrigin,
    ) -> Result<bool, String> {
        let evidence = observed.evidence.get(index).ok_or("native offer missing")?;
        let id = input_id(&evidence.namespace, &evidence.ticket)?;
        let custody = self.custody().await?;
        let offer = native_resubmit::Offered(observed, current, index, origin);
        let stamp = self.stamp(&custody).await.ok();
        if stamp
            .as_ref()
            .is_some_and(|stamp| self.offered.holds(&id, stamp, Some(&offer)))
        {
            return Ok(false);
        }
        let failures = native_resubmit::db_failures(self.channel);
        let result = self.offer_held(&offer, &id, custody).await;
        if let Some(stamp) = stamp {
            let _ = self.offered.record(
                (id, self.channel),
                stamp.with_offer(offer),
                &result,
                failures,
                true,
            );
        } else {
            self.offered.forget(&id);
        }
        result
    }

    async fn offer_held(
        &self,
        native_resubmit::Offered(observed, current, index, origin): &native_resubmit::Offered,
        id: &str,
        (live, boot): Custody,
    ) -> Result<bool, String> {
        self.origin(origin)?;
        if observed.binding.channel_id != self.channel
            || observed.binding.source != origin.record.source
            || observed.binding_seq != origin.binding_seq
            || observed.generation != self.shared.restart.current_generation
        {
            return Err("native owner stamp superseded".into());
        }
        let evidence = observed
            .evidence
            .get(*index)
            .ok_or("native offer missing")?;
        let job = if let Some(prepared) = live.into_iter().find(|p| {
            p.ticket.channel_id == evidence.ticket.channel_id
                && p.namespace == evidence.namespace
                && p.ticket.key == evidence.ticket.key
        }) {
            if prepared.key.generation != observed.generation {
                return Err("native offer cannot adopt old-generation debt".into());
            }
            let ticket = prepared.bound_ticket(&prepared.history)?;
            if ticket != evidence.ticket {
                return Err("native offer ticket changed".into());
            }
            let settlement = prepared
                .history
                .native_settlement(&prepared.namespace, &ticket)?;
            if settlement.outcome.is_some() {
                return Ok(settlement.cleanup_complete);
            }
            let target = &ticket.source.as_ref().ok_or("native source absent")?.target;
            check_target(target, origin)?;
            let mut work = prepared
                .admit(
                    observed,
                    current,
                    *index,
                    target,
                    &prepared.history,
                    &self.shared,
                )
                .await?;
            let history = prepared.history.clone();
            drop(prepared);
            work.source_fence = Some(self.fence(origin.clone()));
            let (ack, rx) = oneshot::channel();
            self.shared
                .turn_finalizer
                .tx
                .send(FinalizeMsg::NativeRemember {
                    work: Box::new(work.clone()),
                    ack,
                })
                .map_err(|_| "native row custody unavailable")?;
            rx.await
                .map_err(|_| "native row custody acknowledgement lost")??;
            Job::Live(Box::new(work), history)
        } else {
            let input = boot
                .into_iter()
                .find(|p| {
                    let (ns, t) = p.identity();
                    ns == evidence.namespace && t.key == evidence.ticket.key
                })
                .ok_or("native offer has no prepared custody")?;
            let history = Registry::runtime()?;
            let input = input.refreshed(&history)?;
            let (namespace, ticket) = input.identity();
            if ticket != &evidence.ticket
                || ticket
                    .owning_episode
                    .as_ref()
                    .is_some_and(|e| e.generation >= observed.generation)
            {
                return Err("native boot offer identity changed".into());
            }
            let settlement = history.native_settlement(namespace, ticket)?;
            if settlement.outcome.is_some() {
                return input.settle_saved(&self.shared).await;
            }
            if settlement.extra.get("any_key") != Some(&serde_json::Value::Bool(true)) {
                return Err("native boot original has no key receipt".into());
            }
            let target = &ticket
                .source
                .as_ref()
                .ok_or("native boot source absent")?
                .target;
            check_target(target, origin)?;
            let proof = source_evidence(observed, current, *index, target)?;
            let outcome = Outcome {
                disposition: proof.disposition.clone(),
                range: Some([proof.range.0, proof.range.1]),
                extra: serde_json::Map::from_iter([(
                    "native_proof".into(),
                    serde_json::to_value(&proof).map_err(|e| e.to_string())?,
                )]),
            };
            let mut proof = BootProof {
                outcome,
                fingerprint: observed.registrations_fingerprint.clone(),
                devices: observed.devices.clone(),
                fence: self.fence(origin.clone()),
                refused: None,
            };
            if let Some(Job::Boot(_, _, Some(kept))) = self
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(id)
                && kept.same_record(&proof)
            {
                proof.refused = kept.refused.clone();
            }
            Job::Boot(Box::new(input), history, Some(Box::new(proof)))
        };
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_owned(), job.clone());
        self.retry_on_poll();
        self.retried.forget(id);
        self.submit(id, job).await
    }
}
fn check_target(target: &serde_json::Value, origin: &NoticeOrigin) -> Result<(), String> {
    if target["owner"] != origin.logical_session
        || target["execution_nonce"] != origin.execution_nonce
    {
        return Err("native target differs from the source owner".into());
    }
    Ok(())
}
impl EvidencePort for Port {
    fn work_stamp(&self) -> WorkSample {
        use crate::services::discord::inflight::{inflight_runtime_root, inflight_state_path};
        use crate::services::tui_prompt_dedupe::binding_events;
        let Some(registry) = &self.registry else {
            return WorkSample::Untracked;
        };
        let registry_revision = {
            let mut observed = match self.registry_seen.try_lock() {
                Ok(seen) => seen,
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => return WorkSample::Deferred,
            };
            match registry.try_native_classification_revision_since(self.channel, &mut observed) {
                Ok(Some(revision)) => revision,
                Ok(None) => return WorkSample::Deferred,
                Err(_) => return WorkSample::Untracked,
            }
        };
        let sample = || {
            let paths = [
                inflight_runtime_root()
                    .map(|root| inflight_state_path(&root, &ProviderKind::Claude, self.channel)),
                binding_events::log_path(self.channel).ok()?,
            ];
            let mut files = [None, None];
            for (file, path) in files.iter_mut().zip(paths) {
                if let Some(path) = path {
                    *file = native_resubmit::file_stamp(&path).ok()?;
                }
            }
            let waiting = self
                .retry_at
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some();
            let pool = waiting.then(|| self.shared.pg_pool.as_ref()).flatten();
            Some(WorkStamp {
                revision: native_resubmit::retry_epoch(self.channel),
                registry_revision,
                generation: self.shared.restart.current_generation,
                files,
                pg_ready: pool.map(|pool| {
                    pool.num_idle() > 0 || pool.size() < pool.options().get_max_connections()
                }),
            })
        };
        sample().map_or(WorkSample::Untracked, WorkSample::Ready)
    }

    fn retry_pending(&self) -> bool {
        let deadline = *self.retry_at.lock().unwrap_or_else(|e| e.into_inner());
        deadline.map_or_else(
            || {
                !self
                    .pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_empty()
            },
            |deadline| tokio::time::Instant::now() >= deadline,
        )
    }

    fn snapshot(
        &self,
        origin: NoticeOrigin,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Snapshot, String>> + Send + '_>>
    {
        Box::pin(async move {
            self.changed_snapshot(origin, None, false)
                .await?
                .ok_or("native snapshot missing".into())
        })
    }
    fn snapshot_since<'a>(
        &'a self,
        origin: NoticeOrigin,
        known: Option<&'a [u64]>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Option<Snapshot>, String>> + Send + 'a>,
    > {
        Box::pin(self.changed_snapshot(origin, known, true))
    }
    fn offer(
        &self,
        observed: Observation,
        current: Observation,
        index: usize,
        origin: NoticeOrigin,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, String>> + Send + '_>>
    {
        Box::pin(self.offer_input(observed, current, index, origin))
    }
    fn abstain(
        &self,
        observed: Observation,
        current: Observation,
        proofs: (
            Vec<crate::services::tui_o::writer::input_facts::native::Barrier>,
            Vec<crate::services::tui_o::writer::input_facts::native::Barrier>,
        ),
        idle: bool,
        origin: NoticeOrigin,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>> {
        Box::pin(Port::abstain(self, observed, current, proofs, idle, origin))
    }
    fn receipt(
        &self,
        observed: Observation,
        current: Observation,
        origin: NoticeOrigin,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>> {
        Box::pin(self.receipt_input(observed, current, origin))
    }
    fn terminal(
        &self,
        observed: Observation,
        ticket: crate::services::tui_o::writer::input_facts::native::Registration,
        tail: crate::services::tui_o::writer::input_facts::native::terminal::Tail,
        origin: NoticeOrigin,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = crate::services::tui_o::writer::actor::native_input::Terminal,
                > + Send
                + '_,
        >,
    > {
        Box::pin(self.terminal_proof(observed, ticket, tail, origin))
    }
    fn retry(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(self.retry_held())
    }
}

pub(in crate::services::discord::turn_finalizer) fn remember(
    ledger: &mut HashMap<LedgerKey, LedgerEntry>,
    work: &NativeCleanup,
) -> Result<(), String> {
    let evidence = &work.admission.evidence;
    let prepared = ledger
        .values_mut()
        .flat_map(|e| e.native_inputs.values_mut())
        .find(|p| {
            p.ticket.channel_id == evidence.ticket.channel_id
                && p.namespace == evidence.namespace
                && p.ticket.key == evidence.ticket.key
        })
        .ok_or("native prepared custody disappeared")?;
    if prepared.ticket.owning_episode != evidence.ticket.owning_episode
        || prepared.ticket.extra != evidence.ticket.extra
        || prepared
            .ticket
            .source
            .as_ref()
            .is_some_and(|s| Some(s) != evidence.ticket.source.as_ref())
        || match (&prepared.actor, &work.admission.cleanup) {
            (None, None) => false,
            (Some(actor), Some((key, current))) => {
                !Arc::ptr_eq(actor, current) || prepared.key.exact_key() != key.exact_key()
            }
            _ => true,
        }
    {
        return Err("native prepared custody changed".into());
    }
    if let (Some(old), Some(new)) = (&prepared.row_witness, &work.row)
        && (old.started_at != new.started_at || old.turn_start_offset != new.turn_start_offset)
    {
        return Err("native row custody changed".into());
    }
    if prepared.row_witness.is_none()
        && let Some(row) = &work.row
    {
        Arc::make_mut(prepared).row_witness = Some(row.clone());
        TurnFinalizer::reoffer_native(evidence.ticket.channel_id);
    }
    Ok(())
}
pub(in crate::services::discord::turn_finalizer) fn finish_follower(
    ledger: &mut HashMap<LedgerKey, LedgerEntry>,
    work: &NativeCleanup,
) {
    if work.primary_key().is_some() {
        return;
    }
    let e = &work.admission.evidence;
    for entry in ledger.values_mut() {
        let before = entry.native_inputs.len();
        entry.native_inputs.retain(|_, p| {
            !(p.actor.is_none()
                && p.ticket.channel_id == e.ticket.channel_id
                && p.namespace == e.namespace
                && p.ticket.key == e.ticket.key)
        });
        if entry.native_inputs.len() < before
            && entry.native_inputs.is_empty()
            && entry.native_boot_inputs.is_empty()
            && entry.completion_admission.native_input.is_none()
            && entry.turn_key.channel_id.get() == e.ticket.channel_id
            && entry.turn_key.user_msg_id
                == e.ticket.key["identity"]["primary"].as_u64().unwrap_or(0)
        {
            entry.phase = Phase::Finalized;
            entry.finalized_at = Some(Instant::now());
        }
    }
}

pub(super) fn source_evidence(
    observed: &Observation,
    current: &Observation,
    index: usize,
    current_target: &serde_json::Value,
) -> Result<crate::services::tui_o::writer::input_facts::native::Evidence, String> {
    use crate::services::tui_input::human_frame::history::v2::native::Disposition;
    if observed.binding != current.binding
        || observed.generation != current.generation
        || observed.binding_seq != current.binding_seq
        || observed.revision != current.revision
        || observed.through != current.through
        || observed.registrations_fingerprint != current.registrations_fingerprint
        || observed.devices != current.devices
        || observed.terminal != current.terminal
    {
        return Err("native observation superseded".into());
    }
    let evidence = observed
        .evidence
        .get(index)
        .ok_or("native candidate missing")?;
    let source = evidence
        .ticket
        .source
        .as_ref()
        .ok_or("native source missing")?;
    source.validate(&evidence.ticket.key)?;
    if !evidence
        .ticket
        .matches_binding(&observed.binding, &observed.devices)
        || source.target != *current_target
        || evidence.namespace.is_empty()
        || evidence.range.0 < source.offset
        || evidence.range.0 >= evidence.range.1
        || !crate::services::tui_o::writer::input_facts::native::terminal::within(
            observed, evidence,
        )
    {
        return Err("native proof source/range mismatch".into());
    }
    match evidence.disposition {
        Disposition::Executed | Disposition::Cancelled => {
            let membership = evidence
                .membership_range
                .ok_or("native membership missing")?;
            let closer = evidence.closer_range.ok_or("native closer missing")?;
            if evidence.run.is_none()
                || membership.0 < source.offset
                || membership.0 >= membership.1
                || membership.1 != evidence.range.0
                || closer.0 < membership.1
                || closer.0 >= closer.1
                || closer.1 != evidence.range.1
            {
                return Err("native run boundary mismatch".into());
            }
        }
        Disposition::WithdrawnNotExecuted | Disposition::TransferredUnverified => {
            if evidence.run.is_some()
                || evidence.membership_range.is_some()
                || evidence.closer_range.is_some()
                || evidence.membership_row.is_some()
            {
                return Err("native withdrawal carries run authority".into());
            }
        }
        Disposition::OperatorReleased => {
            return Err("native observation is not operator release".into());
        }
    }

    Ok(evidence.clone())
}
