//! Source evidence creates a result; live or restored custody alone grants its cleanup rights.
use super::*;
use crate::services::tui_input::human_frame::history::v2::{
    Registry,
    native::{Outcome, Ticket},
};
use crate::services::tui_o::writer::{
    actor::native_input::{EvidencePort, NativePort, Snapshot},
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
pub mod native_resubmit;
#[path = "native_terminal.rs"]
pub mod native_terminal;
#[path = "native_binding.rs"]
pub(in crate::services::discord) mod source_binding;

pub(in crate::services::discord::turn_finalizer) type Custody = (
    Vec<NativePrepared>,
    Vec<super::super::native_prepare::RestoredInput>,
);
#[derive(Clone)]
enum Job {
    Abstain(Box<native_abstain::Work>),
    Live(Box<NativeCleanup>, Registry),
    Boot(
        Box<super::super::native_prepare::RestoredInput>,
        Registry,
        Option<BootProof>,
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
    pending: Mutex<HashMap<String, Job>>,
    retried: native_resubmit::Seen,
    offered: native_resubmit::Seen,
}

pub fn port(channel: u64, shared: Arc<SharedData>, bindings: Arc<dyn BindingEvents>) -> NativePort {
    NativePort {
        inner: Arc::new(Port {
            channel,
            shared,
            bindings,
            pending: Mutex::new(HashMap::new()),
            retried: Default::default(),
            offered: Default::default(),
        }),
    }
}

#[derive(Clone)]
pub(super) struct SourceFence {
    channel: u64,
    bindings: Arc<dyn BindingEvents>,
    origin: NoticeOrigin,
}

impl SourceFence {
    pub(super) fn commit<T>(&self, write: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        crate::services::tmux_common::with_tmux_source_authority(
            &self.origin.logical_session,
            |_| {
                check_origin(self.bindings.as_ref(), self.channel, &self.origin)?;
                write()
            },
        )
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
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
    fn origin(&self, origin: &NoticeOrigin) -> Result<(), String> {
        check_origin(self.bindings.as_ref(), self.channel, origin)
    }

    fn fence(&self, origin: NoticeOrigin) -> SourceFence {
        SourceFence {
            channel: self.channel,
            bindings: self.bindings.clone(),
            origin,
        }
    }
}

fn check_origin(
    bindings: &dyn BindingEvents,
    channel: u64,
    origin: &NoticeOrigin,
) -> Result<(), String> {
    let events = bindings.binding_events_since(channel, 0)?;
    let event = events
        .iter()
        .find(|e| e.seq == origin.binding_seq)
        .ok_or("native binding missing")?;
    let source = match &event.record {
        BindingRecord::Bound {
            new: BindingTarget::Source(source),
            ..
        } => Some(source),
        BindingRecord::Bound {
            new: BindingTarget::Pending { .. },
            ..
        } => events.iter().find_map(|e| match &e.record {
            BindingRecord::Resolved {
                resolves_seq,
                source,
            } if *resolves_seq == event.seq => Some(source),
            _ => None,
        }),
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
    if events
        .iter()
        .rev()
        .filter(|row| row.seq > origin.binding_seq && row.tmux_session == origin.logical_session)
        .find_map(|row| {
            let (_, new) = row.source_refresh()?;
            crate::services::tui_o::shadow::capture::same_file(new, &origin.record.source)
                .then_some(new)
        })
        .is_some_and(|new| new != &origin.record.source)
    {
        return Err("native source refresh superseded the proof".into());
    }
    Ok(())
}

impl Port {
    async fn histories(&self) -> Result<Vec<Registry>, String> {
        let (live, boot) = self.custody().await?;
        native_resubmit::registries_of(&live, !boot.is_empty())
    }

    async fn changed_snapshot(
        &self,
        origin: NoticeOrigin,
        known: Option<&[u64]>,
    ) -> Result<Option<Snapshot>, String> {
        let histories = self.histories().await?;
        if let Some(known) = known.filter(|known| known.len() == histories.len()) {
            let mut same = true;
            for (history, known) in histories.iter().zip(known) {
                if history.native_classification_revision()? != *known {
                    same = false;
                    break;
                }
            }
            if same {
                return Ok(None);
            }
        }
        self.origin(&origin)?;
        let mut snapshot = Snapshot {
            generation: self.shared.restart.current_generation,
            registrations: Vec::new(),
            registry_revisions: Vec::with_capacity(histories.len()),
            has_open_barrier: false,
        };
        for history in histories {
            let viewed = history.native_classification_for_channel(self.channel)?;
            snapshot.registry_revisions.push(viewed.revision);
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
        index: usize,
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
            .get(index)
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
        let (live, boot) = self.custody().await?;
        // Custody carries the queue owner's actual provider/token namespace, including old debt.
        let history = live
            .iter()
            .find(|p| p.namespace == namespace)
            .map(|p| p.history.clone())
            .or_else(|| {
                boot.iter()
                    .any(|p| p.identity().0 == namespace)
                    .then(Registry::runtime)
                    .and_then(Result::ok)
            })
            .ok_or("native receipt domain custody missing")?;
        let fence = self.fence(origin);
        tokio::task::spawn_blocking(move || {
            fence.commit(|| {
                let (namespace, ticket) = receipt.identity();
                let (kind, row, range, hash) = receipt.record();
                history.try_scoped_native_receipt(
                    namespace,
                    ticket,
                    (kind, row, range, current.through, hash),
                    (&current.registrations_fingerprint, &current.devices),
                )
            })
        })
        .await
        .map_err(|e| e.to_string())?
    }
    async fn submit(&self, id: &str, job: Job) -> Result<bool, String> {
        #[cfg(any(test, feature = "test-support"))]
        native_resubmit::count_try(self.channel);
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
                    let revision = history.native_classification_revision()?;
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
                                .inspect_err(|e| refused = Some(e.clone()))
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
        let events = self.bindings.binding_events_since(self.channel, 0)?;
        if events
            .iter()
            .rev()
            .find(|e| {
                e.channel_id == self.channel
                    && e.provider == current.binding.provider
                    && matches!(e.record, BindingRecord::Bound { .. })
            })
            .is_none_or(|e| e.seq != origin.binding_seq)
        {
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
                _ => native_abstain::Work::capture(input, &self.shared)?,
            };
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id.clone(), Job::Abstain(Box::new(work.clone())));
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
        let offer = (observed.clone(), current.clone(), index, origin.clone());
        let stamp = self.stamp(&custody, Some(offer)).await?;
        if self.offered.holds(&id, &stamp) {
            return Ok(false);
        }
        let failures = native_resubmit::db_failures(self.channel);
        let result = self
            .offer_held(observed, current, index, origin, custody)
            .await;
        let id = (id, self.channel);
        self.offered.record(id, stamp, &result, failures);
        result
    }

    async fn offer_held(
        &self,
        observed: Observation,
        current: Observation,
        index: usize,
        origin: NoticeOrigin,
        (live, boot): Custody,
    ) -> Result<bool, String> {
        #[cfg(any(test, feature = "test-support"))]
        native_resubmit::count_try(self.channel);
        self.origin(&origin)?;
        if observed.binding.channel_id != self.channel
            || observed.binding.source != origin.record.source
            || observed.binding_seq != origin.binding_seq
            || observed.generation != self.shared.restart.current_generation
        {
            return Err("native owner stamp superseded".into());
        }
        let evidence = observed.evidence.get(index).ok_or("native offer missing")?;
        let id = input_id(&evidence.namespace, &evidence.ticket)?;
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
            check_target(target, &origin)?;
            let mut work = prepared
                .admit(
                    &observed,
                    &current,
                    index,
                    target,
                    &prepared.history,
                    &self.shared,
                )
                .await?;
            work.source_fence = Some(self.fence(origin));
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
            Job::Live(Box::new(work), prepared.history)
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
            check_target(target, &origin)?;
            let proof = source_evidence(&observed, &current, index, target)?;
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
                fence: self.fence(origin),
                refused: None,
            };
            if let Some(Job::Boot(_, _, Some(kept))) = self
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&id)
                && kept.same_record(&proof)
            {
                proof.refused = kept.refused.clone();
            }
            Job::Boot(Box::new(input), history, Some(proof))
        };
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.clone(), job.clone());
        self.submit(&id, job).await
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
    fn snapshot(
        &self,
        origin: NoticeOrigin,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Snapshot, String>> + Send + '_>>
    {
        Box::pin(async move {
            self.changed_snapshot(origin, None)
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
        Box::pin(self.changed_snapshot(origin, known))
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
        index: usize,
        origin: NoticeOrigin,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>> {
        Box::pin(self.receipt_input(observed, current, index, origin))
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
        Box::pin(async move {
            self.retry_source_bindings().await;
            let pending = self
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let custody = self.custody().await;
            let stamp = match &custody {
                Ok(custody) => self.stamp(custody, None).await.ok(),
                Err(_) => None,
            };
            let held = |id: &str| stamp.as_ref().is_some_and(|s| self.retried.holds(id, s));
            // `None` is custody with nothing to submit, remembered so it is not read again.
            let mut jobs: HashMap<_, _> = (pending.into_iter())
                .filter(|(id, _)| !held(id))
                .map(|(id, job)| (id, Some(job)))
                .collect();
            if let Ok((live, boot)) = custody {
                for input in live {
                    let Ok(id) = input_id(&input.namespace, &input.ticket) else {
                        continue;
                    };
                    if held(&id) {
                        continue;
                    }
                    match self.saved_live(&input) {
                        Ok(Some(job)) => {
                            jobs.insert(id, Some(job));
                        }
                        Ok(None) => {
                            jobs.entry(id).or_insert(None);
                        }
                        Err(_) => {}
                    }
                }
                if let Ok(history) = Registry::runtime() {
                    for input in boot {
                        let (ns, t) = input.identity();
                        let Ok(id) = input_id(ns, t) else {
                            continue;
                        };
                        if held(&id) {
                            continue;
                        }
                        let Ok(input) = input.refreshed(&history) else {
                            continue;
                        };
                        let (ns, t) = input.identity();
                        match history.native_settlement(ns, t) {
                            Ok(saved) if saved.outcome.is_some() && !saved.cleanup_complete => {
                                let job = Job::Boot(Box::new(input), history.clone(), None);
                                jobs.insert(id, Some(job));
                            }
                            Ok(_) => {
                                jobs.entry(id).or_insert(None);
                            }
                            Err(_) => {}
                        }
                    }
                }
            }
            for (id, job) in jobs {
                let failures = native_resubmit::db_failures(self.channel);
                let result = match job {
                    Some(job) => self.submit(&id, job).await,
                    None => Ok(false),
                };
                if let Err(error) = &result {
                    tracing::debug!(channel_id = self.channel, %error, "native acknowledgement remains pending");
                }
                if let Some(stamp) = &stamp {
                    let id = (id, self.channel);
                    self.retried.record(id, stamp.clone(), &result, failures);
                }
            }
        })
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
    if prepared.row_witness.is_none() {
        prepared.row_witness = work.row.clone();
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
