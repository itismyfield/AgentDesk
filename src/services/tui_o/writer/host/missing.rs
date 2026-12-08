//! A missing-source host keeps its claim until stable evidence changes or it is stopped.
use super::super::binding::{BindingRecord, BindingTarget};
use super::super::{ProducerObservation, ProducerPresence};
use super::*;
use crate::services::tui_o::shadow::SourceId;

type Binding = Option<(SourceId, String)>;
#[derive(Default)]
pub(super) struct Observation {
    retry: bool,
    start_absent: bool,
    producer: Option<ProducerObservation>,
    binding: Option<Binding>,
}
impl Observation {
    pub(super) async fn read<I: HostIo>(host: &Hosted<'_, I>) -> Self {
        Self {
            binding: binding(host),
            producer: host
                .io
                .producer_observation(host.channel, host.provider)
                .await,
            ..Self::default()
        }
    }
    pub(super) fn absent(&self) -> bool {
        self.producer
            .as_ref()
            .is_some_and(|p| p.presence == ProducerPresence::Absent)
    }
    pub(super) async fn starting<I: HostIo>(&mut self, host: &Hosted<'_, I>) -> bool {
        loop {
            let next = Self::read(host).await;
            if !self.retry || (next.producer.is_some() && next.binding.is_some()) {
                self.retry = false;
                self.start_absent = self.record(next);
                return self.start_absent;
            }
            tracing::debug!(
                channel = host.channel,
                "[tui_o] missing-source retry awaits readable metadata"
            );
            tokio::time::sleep(actor::POLL_INTERVAL).await;
        }
    }
    /// A failed read cannot erase consumed identities; absence comes from the fresh sample.
    fn record(&mut self, next: Self) -> bool {
        let absent = next.absent();
        if let Some(mut producer) = next.producer {
            if producer.incarnation.is_none() {
                producer.incarnation = self.producer.as_ref().and_then(|p| p.incarnation.clone());
            }
            self.producer = Some(producer);
        }
        if next.binding.as_ref().is_some_and(Option::is_some) || self.binding.is_none() {
            self.binding = next.binding.or(self.binding.take());
        }
        absent
    }
    pub(super) fn sessionless_runtime_loss(
        &self,
        source: &SourceId,
        known: &[(SourceId, bool)],
        ready: bool,
    ) -> bool {
        // A source the ready actor attached after the store's cursors was lost at runtime too.
        let runtime = known
            .iter()
            .find(|(id, _)| id == source)
            .map_or(ready, |(_, present)| *present);
        self.start_absent && runtime
    }

    pub(super) async fn wait_for_evidence<I: HostIo>(
        &mut self,
        host: &Hosted<'_, I>,
        source: &SourceId,
        known: &[(SourceId, bool)],
    ) {
        // A verified Codex clear can make the producer absent before the new source is proven.
        let require_successor = host.provider == ShadowProvider::Codex
            && crate::services::tui_prompt_dedupe::codex_verified_channel_requires_proof(
                host.channel,
            );
        let mut bindings = require_successor.then(|| host.bindings.subscribe(host.channel));
        loop {
            if std::fs::metadata(&source.path).is_ok() {
                break;
            }
            let next = if require_successor {
                // Presence cannot release a verified hold. An activity read here can also
                // supersede the queued start's absence observation on the same channel.
                // starting() reads the producer again once there is evidence for a retry.
                Self {
                    binding: binding(host),
                    ..Self::default()
                }
            } else {
                Self::read(host).await
            };
            let presence_changed = match (&self.producer, &next.producer) {
                (Some(old), Some(new)) => {
                    old.presence != new.presence
                        || (new.incarnation.is_some() && old.incarnation != new.incarnation)
                }
                (None, Some(new)) => new.presence == ProducerPresence::Absent,
                _ => false,
            };
            let binding_changed = next.binding.as_ref().and_then(|b| b.as_ref()).is_some_and(
                |(new_source, nonce)| {
                    if require_successor && new_source == source {
                        return false;
                    }
                    match &self.binding {
                        Some(old) => old.as_ref().is_none_or(|(old_source, old_nonce)| {
                            old_source != new_source || (!nonce.is_empty() && old_nonce != nonce)
                        }),
                        None => !known.iter().any(|(id, _)| id == new_source),
                    }
                },
            );
            self.record(next);
            if binding_changed || presence_changed {
                break;
            }
            tracing::trace!(
                channel = host.channel,
                "[tui_o] missing-source retry remains parked"
            );
            if let Some(bindings) = &mut bindings {
                tokio::select! {
                    Ok(()) = bindings.changed() => {}
                    () = tokio::time::sleep(actor::POLL_INTERVAL) => {}
                }
            } else {
                tokio::time::sleep(actor::POLL_INTERVAL).await;
            }
        }
        self.retry = true;
        tracing::debug!(
            channel = host.channel,
            "[tui_o] missing-source evidence changed; recovering"
        );
    }
}
fn binding<I: HostIo>(host: &Hosted<'_, I>) -> Option<Binding> {
    let events = host.bindings.binding_events_since(host.channel, 0).ok()?;
    if events.iter().enumerate().any(|(index, event)| {
        event.seq != index as u64 + 1
            || event.channel_id != host.channel
            || event.provider != host.provider
    }) {
        return None;
    }
    Some(
        events
            .into_iter()
            .filter_map(|event| match event.record {
                BindingRecord::Bound {
                    new: BindingTarget::Source(source),
                    ..
                }
                | BindingRecord::Resolved { source, .. } => Some((source, event.execution_nonce)),
                _ => None,
            })
            .next_back(),
    )
}
