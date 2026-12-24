//! A missing-source host keeps its claim until stable evidence changes or it is stopped.
pub(super) use super::super::adoption::missing_source as missing;
#[cfg(unix)]
use super::super::binding::BindingLog;
use super::super::binding::{BindingCause, BindingEvent, BindingRecord, BindingTarget};
use super::super::rotation::bound_source;
use super::super::{ProducerObservation, ProducerPresence};
use super::*;
#[cfg(unix)]
use crate::services::claude::herdr_turn::handoff::MissingWriterAdmission;
use crate::services::tui_o::cutover::claude_thread::hook_verified;
use crate::services::tui_o::shadow::{SourceId, capture::same_file};
use crate::services::tui_o::store::{StoreError, spool::source_key};
#[cfg(unix)]
use crate::services::tui_prompt_dedupe::binding_events as p5;

const MISSING_PATH: &str = "turn_presence.missing";
type Binding = Option<(SourceId, String)>;

pub(super) enum ClaudeEvidence {
    Dormant(u64),
    Successor(SourceId),
}

#[cfg(unix)]
pub type MissingEligibility = fn(
    u64,
    Option<&str>,
    Option<&crate::db::dispatched_sessions::hosted_execution::HostedObservation>,
    &crate::config::session_hosts::ChannelEndpoint,
) -> bool;

pub(super) struct ClaudeMissing {
    source: SourceId,
    pinned: SourceId,
    pane: String,
    nonce: String,
    floor: u64,
    applied: usize,
    #[cfg(unix)]
    scope: Option<(sqlx::PgPool, String, MissingEligibility)>,
}

impl ClaudeMissing {
    pub(super) fn identify<I: HostIo>(
        host: &Hosted<'_, I>,
        store: &ChannelStore,
        source: &SourceId,
    ) -> Option<Self> {
        if host.provider != ShadowProvider::Claude
            || configured_herdr(host.channel).is_none()
            || !missing(source)
        {
            return None;
        }
        if !retirable(store, source).ok()? {
            return None;
        }
        let events = records(host)?;
        let (previous, pinned) = verified_binding(&events, source)?;
        let applied = store.binding_checkpoint().ok()?.unwrap_or_default();
        Some(Self {
            source: source.clone(),
            pinned: pinned.clone(),
            pane: previous.tmux_session.clone(),
            nonce: previous.execution_nonce.clone(),
            floor: previous.seq,
            applied: usize::try_from(applied).ok()?,
            #[cfg(unix)]
            scope: host
                .io
                .hosted_scope()
                .map(|(pool, token, eligible)| (pool.clone(), token.to_owned(), eligible)),
        })
    }

    #[cfg(unix)]
    pub(super) async fn retired_at_endpoint(&self, channel: u64) -> bool {
        use crate::config::session_hosts;
        use crate::db::dispatched_session_canonical_identity::{
            CanonicalSessionIdentity, SessionIdentityKind,
        };
        use crate::db::dispatched_sessions::hosted_execution::{
            HostedLookup, HostedLookupKey, load_hosted_execution_pg,
        };
        let (Some((pool, token, eligible)), Some(endpoint)) =
            (&self.scope, configured_herdr(channel))
        else {
            return false;
        };
        if session_hosts::local_node().as_deref() != Some(endpoint.execution_node.as_str())
            || crate::services::herdr_admission::check().is_err()
        {
            return false;
        }
        let identity = CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash: token,
            channel_id: &channel.to_string(),
        };
        let key = HostedLookupKey::Canonical {
            provider: "claude",
            identity,
        };
        use tracing::Instrument as _;
        let HostedLookup::Found(row) = load_hosted_execution_pg(pool, key)
            .instrument(crate::logging::pg_census::path(MISSING_PATH))
            .await
        else {
            return false;
        };
        eligible(channel, row.session_key(), Some(&row), &endpoint)
    }

    #[cfg(unix)]
    pub(super) fn admits(
        &self,
        channel: u64,
        pane: &str,
        retired_nonce: &str,
        installing: Option<&str>,
    ) -> Option<MissingWriterAdmission> {
        use crate::services::tui_o::cutover::claude_thread::superseded_before_binding;
        if pane != self.pane || !missing(&self.pinned) {
            return None;
        }
        let (pin, history) = p5::claude_history(channel, pane, Some(retired_nonce)).ok()?;
        if pin.as_ref() != Some(&self.pinned) || !history.complete {
            return None;
        }
        if history.awaiting.is_none() && retired_nonce == self.nonce {
            return history
                .current
                .is_some_and(|current| current.pin.as_ref() == Some(&self.pinned))
                .then_some(MissingWriterAdmission::Existing);
        }
        let events = read_records(&BindingLog, channel, ShadowProvider::Claude)?;
        let (parked, pending) = self.after_floor(&events)?;
        if history.awaiting.is_none() {
            return (pending.is_empty()
                && parked.last().is_some_and(|binding| {
                    superseded_before_binding(binding, &self.pinned, retired_nonce, installing)
                }))
            .then_some(MissingWriterAdmission::UnboundSuccessor);
        }
        pending
            .iter()
            .rfind(|event| !rejected(event))
            .is_some_and(|last| {
                last.execution_nonce == retired_nonce
                    && self.dead_pending(last)
                    && pending
                        .iter()
                        .all(|event| rejected(event) || self.dead_pending(event))
            })
            .then_some(MissingWriterAdmission::Existing)
    }

    fn after_floor<'a>(
        &self,
        events: &'a [BindingEvent],
    ) -> Option<(&'a [BindingEvent], &'a [BindingEvent])> {
        let floor = usize::try_from(self.floor).ok()?;
        (floor <= events.len()).then(|| events.split_at(floor))
    }

    fn launch<'a>(&self, event: &'a BindingEvent) -> Option<&'a BindingTarget> {
        if event.tmux_session != self.pane || event.execution_nonce.is_empty() {
            return None;
        }
        match &event.record {
            BindingRecord::Bound {
                old: Some(old),
                new,
                cause: BindingCause::Startup | BindingCause::Clear,
                parent_hint: None,
                ..
            } if *old == self.pinned => Some(new),
            _ => None,
        }
    }

    fn dead_pending(&self, event: &BindingEvent) -> bool {
        use crate::services::tui_o::cutover::claude_thread::owns_binding_context;
        self.launch(event).is_some()
            && super::super::adoption::dead_pending(event, |_| owns_binding_context(event))
    }

    fn settled_parked_prefix(&self, parked: &[BindingEvent]) -> bool {
        use super::super::adoption::{Hold, logged};
        let unapplied = parked.get(self.applied..).unwrap_or_default();
        if unapplied
            .iter()
            .any(|event| !rejected(event) && event.tmux_session != self.pane)
        {
            return false;
        }
        match logged(unapplied) {
            Ok((bound, named)) => bound
                .into_iter()
                .chain(named)
                .all(|source| same_file(source, &self.pinned)),
            Err(refused) => refused.hold == Hold::Final,
        }
    }

    fn successor<I: HostIo>(&self, host: &Hosted<'_, I>) -> Option<(SourceId, u64)> {
        use crate::services::tui_o::cutover::claude_thread::matches_prelaunch_source;
        let events = records(host)?;
        let (parked, next) = self.after_floor(&events)?;
        let latest = next.iter().rfind(|event| !rejected(event))?;
        let successor = bound_source(latest)?;
        if successor.session_id == self.pinned.session_id || successor.path == self.pinned.path {
            return None;
        }
        let first = next.iter().find(|event| bound_source(event).is_some())?;
        let start = match &first.record {
            BindingRecord::Resolved { resolves_seq, .. } if *resolves_seq < first.seq => {
                events.get(usize::try_from(resolves_seq.checked_sub(1)?).ok()?)?
            }
            _ => first,
        };
        let target = self.launch(start)?;
        let named = match target {
            BindingTarget::Source(source) => source == successor && start.seq == first.seq,
            BindingTarget::Pending {
                payload_session_id,
                payload_transcript_path,
            } => {
                payload_session_id == &successor.session_id
                    && payload_transcript_path == &successor.path
            }
        };
        let (abandoned, transition) =
            next.split_at(usize::try_from(start.seq.checked_sub(self.floor + 1)?).ok()?);
        if !named
            || !abandoned.iter().all(|event| rejected(event)
                || (event.execution_nonce != start.execution_nonce && self.dead_pending(event)))
            || transition.iter().skip(1).any(|event| {
                !rejected(event) && (event.tmux_session != self.pane
                    || event.execution_nonce != start.execution_nonce
                    || bound_source(event) != Some(successor)
                    || (event.seq != first.seq && !matches!(&event.record,
                        BindingRecord::Bound {old: Some(old), parent_hint: None, ..} if old == successor)))
            })
            || !self.settled_parked_prefix(parked)
            || super::super::adoption::logged(transition).is_err()
            || !matches_prelaunch_source(start, &successor.session_id)
            || !hook_verified(latest, successor)
        {
            return None;
        }
        let meta = crate::services::tui_o::shadow::capture::stat::path(&successor.path).ok()?;
        let (dev, ino) = crate::services::tui_o::shadow::capture::file_identity(&meta);
        (meta.is_file() && (successor.dev, successor.ino) == (dev, ino))
            .then(|| (successor.clone(), start.seq - 1))
    }

    fn no_successor<I: HostIo>(&self, host: &Hosted<'_, I>) -> Option<bool> {
        records(host).map(|events| {
            self.applied <= events.len()
                && events
                    .iter()
                    .rfind(|event| !rejected(event))
                    .is_some_and(|last| {
                        last.seq == self.floor
                            && last.tmux_session == self.pane
                            && last.execution_nonce == self.nonce
                            && bound_source(last) == Some(&self.pinned)
                            && hook_verified(last, &self.pinned)
                    })
                && self.settled_parked_prefix(&events)
        })
    }

    async fn dormant<I: HostIo>(&self, host: &Hosted<'_, I>) -> Option<bool> {
        if !self.no_successor(host)? {
            return Some(false);
        }
        let sample = read_missing_producer(host.io, host.channel, host.provider).await?;
        Some(sample.presence == ProducerPresence::Absent)
    }

    pub(super) fn retire<I: HostIo>(
        &self,
        host: &Hosted<'_, I>,
        store: &mut ChannelStore,
        evidence: &ClaudeEvidence,
    ) -> Result<bool, StoreError> {
        use crate::services::session_host::try_with_tmux_source_authority;
        try_with_tmux_source_authority(&self.pane, |_| {
            if *host.stopping.borrow()
                || !owned_now(host.gate)
                || !retirable(store, &self.source)?
                || !missing(&self.source)
            {
                return Ok(false);
            }
            let through = match evidence {
                ClaudeEvidence::Successor(expected) => {
                    let Some((_, through)) = self
                        .successor(host)
                        .filter(|(current, _)| current == expected)
                    else {
                        return Ok(false);
                    };
                    through
                }
                ClaudeEvidence::Dormant(epoch)
                    if host.gate.current().epoch() == Some(*epoch)
                        && self.no_successor(host) == Some(true) =>
                {
                    self.floor
                }
                ClaudeEvidence::Dormant(_) => return Ok(false),
            };
            let (rotation, checkpoint, _) = store.binding_snapshot()?;
            if checkpoint.is_none_or(|seq| seq < through) {
                store.commit_binding(&rotation, through, None, None)?;
            }
            store.set_retired(&self.source, true).map(|()| true)
        })
        .unwrap_or(Ok(false))
    }
}

fn verified_binding<'a>(
    events: &'a [BindingEvent],
    source: &SourceId,
) -> Option<(&'a BindingEvent, &'a SourceId)> {
    let (previous, pinned) = events.iter().rev().find_map(|event| {
        bound_source(event)
            .filter(|pinned| same_file(source, pinned))
            .map(|pinned| (event, pinned))
    })?;
    hook_verified(previous, pinned).then_some((previous, pinned))
}

#[cfg(unix)]
pub(super) fn prepare_absence<I: HostIo>(
    host: &Hosted<'_, I>,
    store: &mut ChannelStore,
    epoch: Option<u64>,
) -> Result<bool, StoreError> {
    if host.provider != ShadowProvider::Claude || configured_herdr(host.channel).is_none() {
        return Ok(true);
    }
    let Some(events) = records(host) else {
        return Ok(true);
    };
    let Some(latest) = events.iter().rfind(|event| !rejected(event)) else {
        return Ok(true);
    };
    let Some(pin) = bound_source(latest) else {
        return Ok(!pending_predecessor_needs_retry(&events, latest, store));
    };
    let source = store
        .cursors()
        .find(|cursor| !cursor.retired && same_file(&cursor.source, pin) && missing(&cursor.source))
        .map(|cursor| cursor.source.clone());
    let Some(source) = source.filter(|_| hook_verified(latest, pin)) else {
        return Ok(true);
    };
    let Some(epoch) = epoch else { return Ok(false) };
    let Some(claim) = ClaudeMissing::identify(host, store, &source) else {
        return Ok(false);
    };
    if (claim.applied as u64) < claim.floor {
        return Ok(false);
    }
    claim.retire(host, store, &ClaudeEvidence::Dormant(epoch))
}

#[cfg(unix)]
fn pending_predecessor_needs_retry(
    events: &[BindingEvent],
    pending: &BindingEvent,
    store: &ChannelStore,
) -> bool {
    use crate::services::tui_o::cutover::claude_thread::owns_binding_context;

    let BindingRecord::Bound {
        old: Some(old),
        new: BindingTarget::Pending { .. },
        cause: BindingCause::Startup | BindingCause::Clear,
        parent_hint: None,
        ..
    } = &pending.record
    else {
        return false;
    };
    if events.iter().any(|event| {
        matches!(event.record, BindingRecord::Rejected { closes: Some(seq), .. } if seq == pending.seq)
    }) {
        return false;
    }
    verified_binding(events, old).is_some_and(|(previous, pinned)| {
        previous.tmux_session == pending.tmux_session
            && previous.execution_nonce != pending.execution_nonce
            && owns_binding_context(pending)
            && store.cursors().any(|cursor| {
                !cursor.retired && same_file(&cursor.source, pinned) && missing(&cursor.source)
            })
    })
}

fn configured_herdr(channel: u64) -> Option<crate::config::session_hosts::ChannelEndpoint> {
    use crate::services::session_host::thread_host::{self, PolicyHost};
    match thread_host::parent_policy(channel) {
        PolicyHost::Hosted {
            endpoint,
            via_parent: None,
        } => Some(endpoint),
        _ => None,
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

pub fn read_missing_producer(
    io: &impl HostIo,
    channel: u64,
    provider: ShadowProvider,
) -> impl Future<Output = Option<ProducerObservation>> {
    crate::logging::pg_census::PRESENCE_READER
        .scope(MISSING_PATH, io.producer_observation(channel, provider))
}

#[derive(Default)]
pub(super) struct Observation {
    retry: bool,
    waiting_for_successor: bool,
    start_absent: bool,
    producer: Option<ProducerObservation>,
    binding: Option<Binding>,
}
impl Observation {
    pub(super) async fn read<I: HostIo>(host: &Hosted<'_, I>) -> Self {
        Self {
            binding: binding(host),
            producer: read_missing_producer(host.io, host.channel, host.provider).await,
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
        claude: Option<&Arc<ClaudeMissing>>,
    ) -> Option<ClaudeEvidence> {
        // A verified Codex clear can make the producer absent before the new source is proven.
        let require_successor = host.provider == ShadowProvider::Codex
            && crate::services::tui_prompt_dedupe::codex_verified_channel_requires_proof(
                host.channel,
            );
        let mut bindings = host.bindings.subscribe(host.channel);
        let mut due = (claude.is_none() && !require_successor).then(|| host.io.presence_due());
        let mut retry = true;
        let evidence = loop {
            if std::fs::metadata(&source.path).is_ok() {
                break None;
            }
            if let Some(claude) = claude {
                if let Some((successor, _)) = claude.successor(host) {
                    break Some(ClaudeEvidence::Successor(successor));
                }
                if !self.waiting_for_successor
                    && let Some(epoch) = host.gate.current().epoch()
                    && let Some(dormant) = claude.dormant(host).await
                    && host.gate.current().epoch() == Some(epoch)
                {
                    if dormant {
                        break Some(ClaudeEvidence::Dormant(epoch));
                    }
                    host.allow_fresh(None, Some(claude));
                    self.waiting_for_successor = true;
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
                let current = binding(host);
                if due.as_mut().is_some_and(|check| !check())
                    && !retry
                    && current.is_some()
                    && current == self.binding
                {
                    unchanged(host, &mut bindings).await;
                    continue;
                }
                let producer = read_missing_producer(host.io, host.channel, host.provider).await;
                retry = producer.is_none();
                Self {
                    binding: current,
                    producer,
                    ..Self::default()
                }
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
        evidence
    }
}

async fn unchanged<I: HostIo>(host: &Hosted<'_, I>, bindings: &mut watch::Receiver<u64>) {
    tracing::trace!(
        channel = host.channel,
        "[tui_o] missing-source retry remains parked"
    );
    tokio::select! {
        Ok(()) = bindings.changed() => {}
        () = tokio::time::sleep(actor::POLL_INTERVAL) => {}
    }
}

fn rejected(event: &BindingEvent) -> bool {
    matches!(event.record, BindingRecord::Rejected { .. })
}

fn records<I: HostIo>(host: &Hosted<'_, I>) -> Option<Vec<BindingEvent>> {
    read_records(host.bindings.as_ref(), host.channel, host.provider)
}

fn read_records(
    bindings: &impl BindingEvents,
    channel: u64,
    provider: ShadowProvider,
) -> Option<Vec<BindingEvent>> {
    let events = bindings.binding_events_since(channel, 0).ok()?;
    events
        .iter()
        .enumerate()
        .all(|(index, event)| {
            event.seq == index as u64 + 1
                && event.channel_id == channel
                && event.provider == provider
        })
        .then_some(events)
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
