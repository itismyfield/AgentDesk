//! A missing-source host keeps its claim until stable evidence changes or it is stopped.
use super::super::binding::{BindingCause, BindingEvent, BindingRecord, BindingTarget};
use super::super::rotation::bound_source;
use super::super::{ProducerObservation, ProducerPresence};
use super::*;
use crate::services::tui_o::shadow::{SourceAnomalyKind, SourceId, capture::Fingerprint};
use crate::services::tui_o::store::{StoreError, spool::source_key};
use crate::services::tui_prompt_dedupe::binding_events as p5;

type Binding = Option<(SourceId, String)>;

pub(super) struct ClaudeMissing {
    source: SourceId,
    pane: String,
    nonce: String,
    floor: u64,
}

pub(super) fn missing(source: &SourceId) -> bool {
    matches!(
        Fingerprint::path(source),
        Err((SourceAnomalyKind::Missing, _))
    )
}

impl ClaudeMissing {
    pub(super) fn identify<I: HostIo>(
        host: &Hosted<'_, I>,
        store: &ChannelStore,
        source: &SourceId,
    ) -> Option<Self> {
        if host.provider != ShadowProvider::Claude || !missing(source) {
            return None;
        }
        if !retirable(store, source).ok()? {
            return None;
        }
        let events = records(host)?;
        let previous = events
            .iter()
            .rev()
            .find(|event| bound_source(event) == Some(source))?;
        if !hook_verified(host.channel, previous, source) {
            return None;
        }
        Some(Self {
            source: source.clone(),
            pane: previous.tmux_session.clone(),
            nonce: previous.execution_nonce.clone(),
            floor: previous
                .seq
                .max(store.binding_checkpoint().ok()?.unwrap_or_default()),
        })
    }

    pub(super) fn admits(&self, channel: u64, prior: Option<(&str, &str)>) -> bool {
        prior.is_none_or(|(pane, nonce)| pane == self.pane && nonce == self.nonce)
            && missing(&self.source)
            && p5::claude_history(channel, &self.pane, Some(&self.nonce)).is_ok_and(
                |(pin, history)| {
                    pin.as_ref() == Some(&self.source)
                        && history.complete
                        && history.awaiting.is_none()
                        && history
                            .current
                            .is_some_and(|current| current.pin.as_ref() == Some(&self.source))
                },
            )
    }

    fn successor<I: HostIo>(&self, host: &Hosted<'_, I>, source: &SourceId) -> Option<SourceId> {
        let events = records(host)?;
        let latest = events
            .iter()
            .rev()
            .find(|event| !matches!(event.record, BindingRecord::Rejected { .. }))?;
        let successor = bound_source(latest)?;
        if latest.seq <= self.floor
            || latest.tmux_session != self.pane
            || successor.session_id == source.session_id
            || successor.path == source.path
        {
            return None;
        }
        let binding = match &latest.record {
            BindingRecord::Resolved { resolves_seq, .. } => events.iter().find(|event| {
                event.seq == *resolves_seq && event.tmux_session == latest.tmux_session
                    && event.execution_nonce == latest.execution_nonce
                    && matches!(&event.record, BindingRecord::Bound {
                        new: BindingTarget::Pending { payload_session_id, payload_transcript_path },
                        ..
                    } if payload_session_id == &successor.session_id && payload_transcript_path == &successor.path)
            })?,
            _ => latest,
        };
        if binding.seq <= self.floor
            || !matches!(
                &binding.record,
                BindingRecord::Bound {
                    old: Some(old), cause: BindingCause::Startup | BindingCause::Clear,
                    parent_hint: None, ..
                } if old == source
            )
            || super::super::adoption::logged(&events).is_err()
            || !hook_verified(host.channel, latest, successor)
        {
            return None;
        }
        let meta = std::fs::metadata(&successor.path).ok()?;
        let (dev, ino) = crate::services::tui_o::shadow::capture::file_identity(&meta);
        (meta.is_file() && (successor.dev, successor.ino) == (dev, ino)).then(|| successor.clone())
    }

    pub(super) fn retire<I: HostIo>(
        &self,
        host: &Hosted<'_, I>,
        store: &mut ChannelStore,
        source: &SourceId,
        successor: &SourceId,
    ) -> Result<bool, StoreError> {
        use crate::services::session_host::try_with_tmux_source_authority;
        try_with_tmux_source_authority(&self.pane, |_| {
            if *host.stopping.borrow()
                || !owned_now(host.gate)
                || !retirable(store, source)?
                || self.successor(host, source).as_ref() != Some(successor)
                || !missing(source)
            {
                return Ok(false);
            }
            store.set_retired(source, true).map(|()| true)
        })
        .unwrap_or(Ok(false))
    }
}

fn retirable(store: &ChannelStore, source: &SourceId) -> Result<bool, StoreError> {
    let Some(cursor) = store.cursor(source).filter(|cursor| !cursor.retired) else {
        return Ok(false);
    };
    Ok(store.ledger().unresolved().is_none()
        && !store
            .rotation()?
            .successors
            .get(&source_key(source))
            .is_some_and(|next| {
                next.drain_to
                    .is_some_and(|end| end > cursor.captured_through)
            }))
}

fn hook_verified(channel: u64, event: &BindingEvent, source: &SourceId) -> bool {
    !event.tmux_session.is_empty() && !event.execution_nonce.is_empty()
        && p5::claude_fold::verified_claude_sources(channel).is_ok_and(|events| {
            events.iter().any(|proof| {
                proof.seq == event.seq && proof.tmux_session == event.tmux_session
                    && proof.execution_nonce.as_deref() == Some(event.execution_nonce.as_str())
                    && matches!(&proof.new,
                        p5::BindingTarget::Source(bound) | p5::BindingTarget::Resolved { source: bound, .. }
                        if bound == source)
            })
        })
}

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
        claude: Option<&ClaudeMissing>,
    ) -> Option<SourceId> {
        // A verified Codex clear can make the producer absent before the new source is proven.
        let require_successor = host.provider == ShadowProvider::Codex
            && crate::services::tui_prompt_dedupe::codex_verified_channel_requires_proof(
                host.channel,
            );
        let wait_binding = require_successor || claude.is_some();
        let mut bindings = wait_binding.then(|| host.bindings.subscribe(host.channel));
        let successor = loop {
            if std::fs::metadata(&source.path).is_ok() {
                break None;
            }
            if let Some(claude) = claude {
                if let Some(successor) = claude.successor(host, source) {
                    break Some(successor);
                }
                unchanged(host, &mut bindings).await;
                continue;
            }
            let next = if require_successor {
                // Skip producer reads while parked to avoid superseding queued start observations.
                // starting() checks the producer once source evidence permits a retry.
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
                break None;
            }
            unchanged(host, &mut bindings).await;
        };
        self.retry = true;
        tracing::debug!(
            channel = host.channel,
            "[tui_o] missing-source evidence changed; recovering"
        );
        successor
    }
}

async fn unchanged<I: HostIo>(host: &Hosted<'_, I>, bindings: &mut Option<watch::Receiver<u64>>) {
    tracing::trace!(
        channel = host.channel,
        "[tui_o] missing-source retry remains parked"
    );
    if let Some(bindings) = bindings {
        tokio::select! {
            Ok(()) = bindings.changed() => {}
            () = tokio::time::sleep(actor::POLL_INTERVAL) => {}
        }
    } else {
        tokio::time::sleep(actor::POLL_INTERVAL).await;
    }
}

fn records<I: HostIo>(host: &Hosted<'_, I>) -> Option<Vec<BindingEvent>> {
    let events = host.bindings.binding_events_since(host.channel, 0).ok()?;
    if events.iter().enumerate().any(|(index, event)| {
        event.seq != index as u64 + 1
            || event.channel_id != host.channel
            || event.provider != host.provider
    }) {
        return None;
    }
    Some(events)
}

fn binding<I: HostIo>(host: &Hosted<'_, I>) -> Option<Binding> {
    Some(
        records(host)?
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
