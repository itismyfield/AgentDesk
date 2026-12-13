use crate::services::tui_o::writer::{
    binding::{BindingEvents, BindingRecord, BindingTarget},
    input_facts::native::Observation,
    input_notices::NoticeOrigin,
};

#[path = "native_completion.rs"]
pub mod native_completion;
#[path = "native_terminal.rs"]
pub mod native_terminal;
#[path = "native_binding.rs"]
pub(in crate::services::discord) mod source_binding;

pub(in crate::services::discord::turn_finalizer) fn check_origin(
    bindings: &dyn BindingEvents,
    channel: u64,
    origin: &NoticeOrigin,
) -> Result<Vec<u64>, String> {
    use crate::services::tui_o::shadow::{ShadowProvider, capture::same_file};
    let events = bindings.binding_events_since(channel, 0)?;
    let scoped = |event: &crate::services::tui_o::writer::binding::BindingEvent| {
        event.channel_id == channel
            && event.provider == ShadowProvider::Claude
            && event.tmux_session == origin.logical_session
            && event.execution_nonce == origin.execution_nonce
    };
    let named = |event: &crate::services::tui_o::writer::binding::BindingEvent| match &event.record
    {
        BindingRecord::Bound {
            new: BindingTarget::Source(source),
            ..
        } => Some(source.clone()),
        BindingRecord::Bound {
            new: BindingTarget::Pending { .. },
            ..
        } => events.iter().find_map(|e| match &e.record {
            BindingRecord::Resolved {
                resolves_seq,
                source,
            } if *resolves_seq == event.seq && scoped(e) => Some(source.clone()),
            _ => None,
        }),
        _ => None,
    };
    let mut event = events
        .iter()
        .find(|e| e.seq == origin.binding_seq && scoped(e))
        .ok_or("native binding missing")?;
    if origin.binding_seq == 0
        || origin.execution_nonce.is_empty()
        || named(event).as_ref() != Some(&origin.record.source)
        || events
            .iter()
            .rev()
            .filter(|row| row.seq > origin.binding_seq && scoped(row))
            .find_map(|row| {
                let (_, new) = row.source_refresh()?;
                same_file(new, &origin.record.source).then_some(new)
            })
            .is_some_and(|new| new != &origin.record.source)
    {
        return Err("native source binding superseded".into());
    }
    let mut ordinals = vec![event.seq];
    while let Some((old, new)) = event.source_refresh() {
        if !same_file(old, new) {
            return Err("native source refresh changed physical identity".into());
        }
        let Some(previous) = events.iter().rev().find(|before| {
            before.seq < event.seq && scoped(before) && named(before).as_ref() == Some(old)
        }) else {
            break;
        };
        ordinals.push(previous.seq);
        event = previous;
    }
    Ok(ordinals)
}

pub(in crate::services::discord::turn_finalizer) fn check_target(
    target: &serde_json::Value,
    origin: &NoticeOrigin,
) -> Result<(), String> {
    if target["owner"] != origin.logical_session
        || target["execution_nonce"] != origin.execution_nonce
    {
        return Err("native target differs from the source owner".into());
    }
    Ok(())
}

pub(in crate::services::discord::turn_finalizer) fn source_evidence(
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

#[cfg(all(unix, any(test, feature = "test-support")))]
pub mod acceptance_probe {
    use super::*;
    use crate::services::discord::runtime_store::durable_publish::flush_probe::{
        Gate, Plan, Step, Watch,
    };
    use crate::services::tui_o::writer::{
        actor::native_input::{EvidencePort, NativePort, Snapshot, Terminal},
        input_facts::native::{Barrier, Registration, terminal::Tail},
    };
    use std::{
        future::Future,
        path::Path,
        pin::Pin,
        sync::{Arc, Mutex},
        time::Duration,
    };

    type Reply<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
    type ReceiptSample = (Observation, Observation, NoticeOrigin);

    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct Calls {
        pub submissions: usize,
        pub acknowledgements: usize,
        pub snapshots: usize,
        pub registrations: usize,
        pub foreign_registrations: usize,
    }

    pub struct ReceiptProbe {
        inner: Arc<dyn EvidencePort>,
        channel: u64,
        calls: Mutex<Calls>,
        receipt: Mutex<Option<ReceiptSample>>,
    }

    impl ReceiptProbe {
        pub fn observe(channel: u64, port: NativePort) -> (NativePort, Arc<Self>) {
            let probe = Arc::new(Self {
                inner: port.inner,
                channel,
                calls: Mutex::default(),
                receipt: Mutex::default(),
            });
            (
                NativePort {
                    inner: probe.clone(),
                },
                probe,
            )
        }

        pub fn calls(&self) -> Calls {
            self.calls.lock().unwrap().clone()
        }

        pub fn receipt_counts(&self) -> (usize, usize) {
            let calls = self.calls.lock().unwrap();
            (calls.submissions, calls.acknowledgements)
        }

        pub async fn replay_receipt(&self) -> Result<(), String> {
            let sample = self
                .receipt
                .lock()
                .unwrap()
                .clone()
                .expect("receipt was not acknowledged");
            self.inner.receipt(sample.0, sample.1, sample.2).await
        }

        fn snapshot_received(&self, snapshot: &Snapshot) {
            let mut calls = self.calls.lock().unwrap();
            calls.snapshots += 1;
            calls.registrations += snapshot.registrations.len();
            calls.foreign_registrations += snapshot
                .registrations
                .iter()
                .filter(|registration| registration.ticket.channel_id != self.channel)
                .count();
        }
    }

    impl EvidencePort for ReceiptProbe {
        fn snapshot(&self, origin: NoticeOrigin) -> Reply<'_, Result<Snapshot, String>> {
            Box::pin(async move {
                self.inner
                    .snapshot(origin)
                    .await
                    .inspect(|view| self.snapshot_received(view))
            })
        }

        fn snapshot_since<'a>(
            &'a self,
            origin: NoticeOrigin,
            known: Option<&'a [u64]>,
        ) -> Reply<'a, Result<Option<Snapshot>, String>> {
            Box::pin(async move {
                self.inner
                    .snapshot_since(origin, known)
                    .await
                    .inspect(|view| {
                        if let Some(view) = view {
                            self.snapshot_received(view);
                        }
                    })
            })
        }

        fn receipt(
            &self,
            observed: Observation,
            current: Observation,
            origin: NoticeOrigin,
        ) -> Reply<'_, Result<(), String>> {
            Box::pin(async move {
                self.calls.lock().unwrap().submissions += 1;
                self.inner
                    .receipt(observed.clone(), current.clone(), origin.clone())
                    .await?;
                self.calls.lock().unwrap().acknowledgements += 1;
                *self.receipt.lock().unwrap() = Some((observed, current, origin));
                Ok(())
            })
        }

        fn offer(
            &self,
            observed: Observation,
            current: Observation,
            index: usize,
            origin: NoticeOrigin,
        ) -> Reply<'_, Result<bool, String>> {
            self.inner.offer(observed, current, index, origin)
        }

        fn abstain(
            &self,
            observed: Observation,
            current: Observation,
            proofs: (Vec<Barrier>, Vec<Barrier>),
            idle: bool,
            origin: NoticeOrigin,
        ) -> Reply<'_, Result<(), String>> {
            self.inner.abstain(observed, current, proofs, idle, origin)
        }

        fn terminal(
            &self,
            observed: Observation,
            ticket: Registration,
            tail: Tail,
            origin: NoticeOrigin,
        ) -> Reply<'_, Terminal> {
            self.inner.terminal(observed, ticket, tail, origin)
        }

        fn retry(&self) -> Reply<'_, ()> {
            self.inner.retry()
        }
    }

    pub async fn pending_retry(port: NativePort, cap: Duration) -> tokio::task::JoinHandle<()> {
        let (polled, progress) = tokio::sync::oneshot::channel();
        let job = tokio::spawn(async move {
            let mut retry = port.inner.retry();
            let pending = std::future::poll_fn(|cx| {
                std::task::Poll::Ready(retry.as_mut().poll(cx).is_pending())
            })
            .await;
            let _ = polled.send(pending);
            if pending {
                retry.await;
            }
        });
        assert!(tokio::time::timeout(cap, progress).await.unwrap().unwrap());
        job
    }

    pub fn take_wakes(
        events: &mut tokio::sync::broadcast::Receiver<
            crate::services::discord::turn_completion_events::TurnCompletionEvent,
        >,
        channel: u64,
    ) -> usize {
        use tokio::sync::broadcast::error::TryRecvError;
        std::iter::from_fn(|| match events.try_recv() {
            Ok(event) => Some(event),
            Err(TryRecvError::Empty) => None,
            Err(error) => panic!("completion bus lost evidence: {error}"),
        })
        .filter(|event| event.channel_id.get() == channel && event.queue_is_eligible())
        .count()
    }

    pub async fn phase(
        owner: &crate::services::discord::turn_finalizer::native_effects::ChannelOwner,
        attempt: &crate::services::turn_orchestrator::native_settlement::AttemptId,
    ) -> crate::services::turn_orchestrator::native_settlement::AttemptPhase {
        owner
            .lock()
            .await
            .settlement()
            .attempt(attempt)
            .unwrap()
            .phase
            .clone()
    }

    pub struct PublicationPause {
        gate: Arc<Gate>,
        watch: Watch,
    }

    impl PublicationPause {
        pub fn new(path: &Path) -> Self {
            let gate = Arc::new(Gate::default());
            let watch = Watch::new(
                path,
                Plan {
                    block: Some(gate.clone()),
                    ..Plan::default()
                },
            );
            Self { gate, watch }
        }

        pub async fn entered(&self, cap: Duration) -> bool {
            let gate = self.gate.clone();
            tokio::task::spawn_blocking(move || gate.wait_entered(cap))
                .await
                .unwrap()
        }

        pub fn flushed(&self) -> bool {
            self.watch
                .events()
                .iter()
                .any(|event| event.step == Step::ParentSync && event.ok)
        }
    }

    impl Drop for PublicationPause {
        fn drop(&mut self) {
            self.gate.release();
        }
    }

    pub fn legacy_input(dir: &Path, message: u64) -> serde_json::Value {
        use std::os::unix::fs::MetadataExt;
        let transcript = dir.join("other-channel.jsonl");
        let metadata = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&transcript)
            .unwrap()
            .metadata()
            .unwrap();
        serde_json::json!({
            "identity":{"primary":message,"sources":[{"message_id":message,"queued_generation":1}]},
            "attempt":{"nonce":format!("seed-{message}"),"provider":"claude",
                "target":{"host":"herdr","owner":"other-pane","execution_nonce":"other-execution"},
                "source":{"kind":"existing","session_id":"other","transcript":transcript,
                    "file":[metadata.dev(),metadata.ino()],"offset":0}},
            "original":{"author_id":7},"payload":{"frame":"한국어 원본 입력"}
        })
    }

    pub fn seed_passive(
        history: &crate::services::tui_input::human_frame::history::v2::Registry,
        path: &Path,
        dir: &Path,
        count: usize,
    ) {
        use serde_json::{Value, json};
        let input = legacy_input(dir, 1);
        history.prepare("seed", &input).unwrap();
        history
            .project(
                &json!({"namespace":"seed","terminal_identities":[{"identity":input["identity"]}]}),
            )
            .unwrap();
        let mut snapshot = history.json().unwrap();
        let template = snapshot["passive"][0].clone();
        snapshot["passive"] = Value::Array(
            (0..count)
                .map(|i| {
                    let mut row = template.clone();
                    row["registration"]["key"]["attempt"]["nonce"] =
                        json!(format!("seed-passive-{i}"));
                    row["registration"]["key"]["identity"]["primary"] = json!(100 + i);
                    row["registration"]["key"]["identity"]["sources"][0]["message_id"] =
                        json!(100 + i);
                    row
                })
                .collect(),
        );
        let staged = path.with_extension("seeded");
        std::fs::write(&staged, serde_json::to_vec(&snapshot).unwrap()).unwrap();
        std::fs::rename(&staged, path).unwrap();
        assert_eq!(
            history.json().unwrap()["passive"].as_array().unwrap().len(),
            count
        );
    }

    pub fn published_snapshots(watch: &Watch) -> Vec<String> {
        watch
            .events()
            .into_iter()
            .filter(|event| event.step == Step::ParentSync && event.ok)
            .map(|event| event.target_bytes.expect("flushed snapshot missing bytes"))
            .collect()
    }
}
