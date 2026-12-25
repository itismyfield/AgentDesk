//! Final notice admission stays synchronous through prepare and the first POST poll.

use super::super::pieces::PieceWork;
use super::ownership::NoticeOwner;
use super::{NoticeOrigin, notice_owner};
use crate::services::tui_o::shadow::capture::{Fingerprint, same_file, stat};
use crate::services::tui_o::shadow::{SourceId, SourceRange, UnitKind};
use crate::services::tui_o::store::ChannelStore;
use crate::services::tui_o::store::ledger::exclusion_reason::{
    INPUT_NOTICE_CLEAR, INPUT_NOTICE_MIGRATION_FLOOR, INPUT_NOTICE_SOURCE,
};
use crate::services::tui_o::store::ledger::input_notices::RecordId;
use crate::services::tui_o::store::ledger::{LedgerEntry, SettledCoord};
use crate::services::tui_prompt_dedupe::binding_events::{self as p5, BindingEvent, BindingTarget};
use crate::services::{discord::session_notice::input_notice, session_host};
use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet};
use std::time::SystemTime;
use tokio::time::{Duration, Instant};

mod refusal {
    #[derive(Debug, PartialEq, Eq)]
    pub enum NoticeRefusal {
        Busy,
        /// The channel record does not prove ownership yet.
        OwnershipPending,
        Withheld(String),
        Store(String),
        Violation(String),
    }
}

#[cfg(not(any(test, feature = "test-support")))]
pub(crate) use refusal::NoticeRefusal;
#[cfg(any(test, feature = "test-support"))]
pub use refusal::NoticeRefusal;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static NOTICE_CALLS: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn count_notice_refusal(piece: &PieceWork) {
    if piece.unit_key.kind == UnitKind::InputNotice {
        NOTICE_CALLS.with(|c| {
            let (calls, logs) = c.get();
            c.set((calls, logs + 1));
        });
    }
}

fn withheld(reason: impl Into<String>) -> NoticeRefusal {
    NoticeRefusal::Withheld(reason.into())
}

pub(crate) fn admit_notice<R>(
    piece: &PieceWork,
    store: &mut ChannelStore,
    native: Option<&super::NativeNoticeLookup>,
    coord: Option<&SettledCoord>,
    start: impl FnOnce(&mut ChannelStore) -> R,
) -> Result<R, NoticeRefusal> {
    if piece.unit_key.kind != UnitKind::InputNotice {
        return Ok(start(store));
    }
    #[cfg(any(test, feature = "test-support"))]
    NOTICE_CALLS.with(|c| {
        let (calls, logs) = c.get();
        c.set((calls + 1, logs));
    });
    if let Some(reason) = store.ledger().violation() {
        return Err(NoticeRefusal::Violation(reason.into()));
    }
    if store.ledger().excluded(&piece.unit_key).is_some() {
        return Err(withheld("input notice already acknowledged"));
    }
    let origin = piece
        .notice_origin
        .as_deref()
        .ok_or_else(|| withheld("input notice origin missing"))?;
    let record = &origin.record;
    let notices = store.ledger().input_notices();
    let evidence = notices
        .evidence
        .get(&(record.source.clone(), record.start, record.end))
        .ok_or_else(|| withheld("input notice evidence missing"))?;
    if notices
        .settled
        .contains_key(&(record.source.clone(), record.start, record.end))
    {
        return Err(withheld("input notice record already settled"));
    }
    if piece.unit_key.channel_id != store.init().channel
        || piece.index != 0
        || evidence.unit_key.as_ref() != Some(&piece.unit_key)
        || evidence.payload.as_ref() != Some(&piece.payload)
        || evidence.origin.as_deref() != Some(origin)
        || notices
            .unresolved
            .contains_key(&(record.source.clone(), record.start, record.end))
    {
        return Err(withheld(
            "input notice provenance is incomplete or unresolved",
        ));
    }
    // Every send, a retry of a debt the released build left included, passes the one floor.
    let floored = super::evidence::before_migration_floor(
        notices,
        &evidence.record,
        evidence
            .raw_record()
            .ok_or_else(|| withheld("input notice record already settled"))?,
        evidence.origin.as_deref(),
    );
    let prompt = evidence
        .prompt()
        .map_err(NoticeRefusal::Violation)?
        .ok_or_else(|| withheld("input notice prompt missing"))?;
    if floored {
        return exclude(piece, store, record, coord, INPUT_NOTICE_MIGRATION_FLOOR);
    }
    let written_at = evidence.raw_record().and_then(super::evidence::written_at);
    let command_row_uuid = evidence.command_row_uuid();
    session_host::try_with_tmux_source_authority(&origin.logical_session, |_| {
        let events = p5::records_strict(store.init().channel)
            .map_err(|error| withheld(error.to_string()))?
            .map_err(|error| withheld(format!("input notice binding log: {error:?}")))?;
        if cleared(&events, origin, store)? {
            return exclude(piece, store, record, coord, INPUT_NOTICE_CLEAR);
        }
        if input_notice::input_notice_content(&prompt).is_none() {
            return exclude(piece, store, record, coord, INPUT_NOTICE_SOURCE);
        }
        let reader = reader_of(&events, origin, written_at);
        match notice_owner(
            native,
            &reader,
            &prompt,
            &piece.unit_key.native_key,
            command_row_uuid.as_deref(),
        )
        .map_err(withheld)?
        {
            NoticeOwner::Injected => {
                return exclude(piece, store, record, coord, INPUT_NOTICE_SOURCE);
            }
            NoticeOwner::Pending => return Err(NoticeRefusal::OwnershipPending),
            NoticeOwner::Busy => return Err(NoticeRefusal::Busy),
            NoticeOwner::Unowned => {}
        }
        if written_at
            .is_some_and(|at| ChannelStore::outlived_retention(at.into(), SystemTime::now()))
        {
            return Err(withheld("input notice outlived its retention"));
        }
        match session_host::thread_host::current_execution_cached(store.init().channel).endpoint() {
            Some(endpoint) => {
                session_host::try_notice_fence(&endpoint, &reader.execution_nonce, || start(store))
                    .map_err(|reason| match reason {
                        session_host::HerdrGateRefusal::MutationBusy => NoticeRefusal::Busy,
                        _ => withheld(format!("input notice execution fence: {reason:?}")),
                    })
            }
            None => Ok(start(store)),
        }
    })
    .ok_or(NoticeRefusal::Busy)?
}

fn reader_of(
    events: &[BindingEvent],
    origin: &NoticeOrigin,
    written_at: Option<DateTime<Utc>>,
) -> NoticeOrigin {
    let bound = events.iter().rev().find(|event| {
        !matches!(event.new, BindingTarget::Resolved { .. })
            && event.seq > origin.binding_seq
            && event.tmux_session == origin.logical_session
            && written_at.is_some_and(|at| event.committed_at <= at)
            && bound_source(events, event)
                .is_ok_and(|source| same_file(source, &origin.record.source))
    });
    match bound.and_then(|event| Some((event.seq, event.execution_nonce.clone()?))) {
        Some((binding_seq, execution_nonce)) => NoticeOrigin {
            binding_seq,
            execution_nonce,
            ..origin.clone()
        },
        None => origin.clone(),
    }
}

fn bound_source<'a>(
    events: &'a [BindingEvent],
    event: &'a BindingEvent,
) -> Result<&'a SourceId, NoticeRefusal> {
    if let BindingTarget::Source(source) = &event.new {
        return Ok(source);
    }
    let resolved = if matches!(event.new, BindingTarget::Pending { .. }) {
        let mut matching = events.iter().filter(|row| {
            matches!(row.new, BindingTarget::Resolved { pending_seq, .. } if pending_seq == event.seq)
        });
        let resolved = matching
            .next()
            .ok_or_else(|| withheld("input notice binding pending"))?;
        if matching.next().is_some() {
            return Err(withheld("input notice resolution ambiguous"));
        }
        resolved
    } else {
        event
    };
    let BindingTarget::Resolved {
        pending_seq,
        source,
    } = &resolved.new
    else {
        return Err(withheld("input notice binding is not a source"));
    };
    let pending = events.iter().find(|row| row.seq == *pending_seq);
    let pending = pending.ok_or_else(|| withheld("input notice pending binding missing"))?;
    let BindingTarget::Pending {
        payload_session_id,
        payload_transcript_path,
    } = &pending.new
    else {
        return Err(withheld("input notice resolution has no Pending"));
    };
    if resolved.seq <= pending.seq
        || resolved.tmux_session != pending.tmux_session
        || resolved.execution_nonce != pending.execution_nonce
        || resolved.old != pending.old
        || source.session_id != *payload_session_id
        || payload_transcript_path
            .as_ref()
            .is_some_and(|path| std::path::Path::new(path) != source.path)
        || events.iter().any(|row| {
            pending.seq < row.seq
                && row.seq < resolved.seq
                && row.tmux_session == pending.tmux_session
                && !matches!(row.new, BindingTarget::Rejected { .. })
        })
    {
        return Err(withheld(
            "input notice resolution changed its owner or source",
        ));
    }
    Ok(source)
}

fn cleared(
    events: &[BindingEvent],
    origin: &NoticeOrigin,
    store: &ChannelStore,
) -> Result<bool, NoticeRefusal> {
    let channel = store.init().channel;
    if events
        .iter()
        .any(|event| event.channel_id != channel || event.provider != "claude")
    {
        return Err(withheld("input notice binding log has a foreign owner"));
    }
    let original = events
        .iter()
        .find(|event| event.seq == origin.binding_seq)
        .ok_or_else(|| withheld("input notice original binding missing"))?;
    let attached = bound_source(events, original)?;
    let checkpoint = store
        .binding_checkpoint()
        .map_err(|error| withheld(format!("input notice binding checkpoint: {error:?}")))?
        .unwrap_or(0);
    let current = events
        .iter()
        .rev()
        .filter(|event| event.seq > original.seq)
        .find_map(|event| {
            let BindingTarget::Source(source) = &event.new else {
                return None;
            };
            (event.cause == p5::BindingCause::SameSessionVerified
                && event.tmux_session == origin.logical_session
                && same_file(source, attached))
            .then_some((event.seq, source))
        });
    if let Some((seq, source)) = current
        && (seq > checkpoint || source != &origin.record.source)
    {
        return Err(withheld("input notice source refresh pending"));
    }
    if original.tmux_session != origin.logical_session
        || original.execution_nonce.as_deref() != Some(&origin.execution_nonce)
        || (attached != &origin.record.source && current.is_none())
    {
        return Err(withheld("input notice original binding changed"));
    }
    let mut lineage = vec![attached, &origin.record.source];
    for event in events
        .iter()
        .filter(|event| event.seq > original.seq && event.tmux_session == origin.logical_session)
    {
        if event.old.as_ref().is_some_and(|old| lineage.contains(&old))
            && !matches!(event.new, BindingTarget::Rejected { .. })
        {
            if event.cause == p5::BindingCause::Clear {
                return Ok(true);
            }
            let source = bound_source(events, event)?;
            if !lineage.contains(&source) {
                lineage.push(source);
            }
        }
    }
    for end in store.clear_ends().map_err(withheld)? {
        if end.channel != channel
            || end.provider != "claude"
            || end.tmux_session != origin.logical_session
            || end.basis != "confirmed_clear"
            || end.binding_seq < origin.binding_seq
            || !lineage.contains(&&end.source)
            || !events.iter().any(|event| event.seq == end.binding_seq)
        {
            continue;
        }
        // Clear captures the channel checkpoint, which can include another pane's latest row.
        if let Some(last) = events.iter().rev().find(|event| {
            event.seq <= end.binding_seq
                && event.tmux_session == origin.logical_session
                && !matches!(event.new, BindingTarget::Rejected { .. })
        }) && !matches!(last.new, BindingTarget::Pending { .. })
            && last.execution_nonce.as_deref() == Some(&end.execution_nonce)
            && bound_source(events, last)? == &end.source
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn exclude<R>(
    piece: &PieceWork,
    store: &mut ChannelStore,
    record: &SourceRange,
    coord: Option<&SettledCoord>,
    reason: &str,
) -> Result<R, NoticeRefusal> {
    let settled_coord = coord
        .filter(|coord| coord.source == record.source && coord.range == (record.start..record.end))
        .cloned()
        .unwrap_or_else(|| record.clone().into());
    store
        .append_ledger(LedgerEntry::Excluded {
            unit_key: piece.unit_key.clone(),
            reason: reason.into(),
            settled_coord: Some(settled_coord),
        })
        .map_err(|error| NoticeRefusal::Store(format!("{error:?}")))?;
    match store.ledger().violation() {
        Some(reason) => Err(NoticeRefusal::Violation(reason.into())),
        None => Err(withheld(reason)),
    }
}

const RETRY_FIRST: Duration = Duration::from_secs(5);
const RETRY_LIMIT: Duration = Duration::from_secs(60);

/// The wait before the retry that follows `repeats` retries with unchanged dependencies.
fn retry_delay(repeats: u32) -> Duration {
    RETRY_FIRST
        .saturating_mul(1 << repeats.min(4))
        .min(RETRY_LIMIT)
}

fn fingerprint(path: &std::path::Path) -> Option<Fingerprint> {
    Fingerprint::of(&stat::path(path).ok()?).ok()
}

#[derive(Clone, PartialEq, Eq)]
struct Dependencies {
    native: Option<Fingerprint>,
    binding: Option<Fingerprint>,
    through: u64,
    prefix: String,
}

struct Kept {
    dependencies: Dependencies,
    revision: u64,
    retry: Option<Instant>,
    /// Retries already spent on these same dependencies and revision.
    repeats: u32,
}

/// Pending work is revisited only after an observable dependency change or a bounded retry; a
/// retry that finds the same dependencies again waits twice as long, up to a minute.
#[derive(Default)]
pub(crate) struct WorkCache {
    records: HashMap<RecordId, Kept>,
    delivery: HashMap<RecordId, Instant>,
}

impl WorkCache {
    pub(crate) fn select(&mut self, store: &ChannelStore) -> HashSet<RecordId> {
        let state = store.ledger().input_notices();
        let open = |id: &RecordId| {
            state
                .evidence
                .get(id)
                .is_some_and(|e| e.raw_record().is_some() && !state.terminal(store.ledger(), id, e))
        };
        self.records.retain(|id, _| open(id));
        self.delivery.retain(|id, _| open(id));
        let mut selected = HashSet::new();
        for (id, deps, revision) in self.survey(store) {
            let kept = self.records.get(id);
            let same =
                kept.is_some_and(|kept| kept.dependencies == deps && kept.revision == revision);
            let unchanged =
                same && kept.is_some_and(|kept| kept.retry.is_none_or(|at| Instant::now() < at));
            if !unchanged {
                let repeats = kept.filter(|_| same).map_or(0, |kept| kept.repeats);
                selected.insert(id.clone());
                self.records.insert(
                    id.clone(),
                    Kept {
                        dependencies: deps,
                        revision,
                        retry: None,
                        repeats,
                    },
                );
            }
        }
        selected
    }

    /// Whether [`Self::select`] would pick nothing now: each unsettled record waits on its retry or
    /// on a dependency that has not changed. Reads stamps only and keeps no state.
    pub(crate) fn waiting(&self, store: &ChannelStore) -> bool {
        self.survey(store).into_iter().all(|(id, deps, revision)| {
            self.records.get(id).is_some_and(|kept| {
                kept.dependencies == deps
                    && kept.revision == revision
                    && kept.retry.is_none_or(|at| Instant::now() < at)
            })
        })
    }

    /// Each unsettled record with its dependencies as they are now and its revision.
    fn survey<'s>(&self, store: &'s ChannelStore) -> Vec<(&'s RecordId, Dependencies, u64)> {
        let state = store.ledger().input_notices();
        let mut open = state
            .evidence
            .iter()
            .filter_map(|(id, evidence)| {
                evidence.raw_record()?;
                if state.terminal(store.ledger(), id, evidence) {
                    return None;
                }
                let revision = state.revision(id);
                let unchanged_debt = state.unresolved.contains_key(id)
                    && self
                        .records
                        .get(id)
                        .is_some_and(|kept| kept.revision == revision);
                (!unchanged_debt).then_some((id, revision))
            })
            .peekable();
        if open.peek().is_none() {
            return Vec::new();
        }
        let binding = p5::log_stamp(store.init().channel);
        let mut sources = HashMap::new();
        open.map(|(id, revision)| {
            let deps = sources.entry(&id.0).or_insert_with(|| {
                let cursor = store.cursor(&id.0);
                Dependencies {
                    native: fingerprint(&id.0.path),
                    binding: binding.clone(),
                    through: cursor.map_or(0, |c| c.captured_through),
                    prefix: cursor.map_or(String::new(), |c| c.prefix_hash.clone()),
                }
            });
            (id, deps.clone(), revision)
        })
        .collect()
    }

    pub(crate) fn track_revisions(
        &mut self,
        selected: &HashSet<RecordId>,
        state: &crate::services::tui_o::store::ledger::input_notices::NoticeState,
    ) {
        for id in selected {
            if let Some(kept) = self.records.get_mut(id) {
                kept.revision = state.revision(id);
            }
        }
    }

    pub(crate) fn delivery_ready(&self, id: &RecordId) -> bool {
        self.delivery.get(id).is_none_or(|at| Instant::now() >= *at)
    }

    pub(crate) fn defer_delivery(&mut self, id: RecordId) {
        self.retry(&id);
        self.delivery
            .insert(id, Instant::now() + Duration::from_secs(5));
    }

    pub(crate) fn retry(&mut self, id: &RecordId) {
        if let Some(kept) = self.records.get_mut(id) {
            kept.retry = Some(Instant::now() + retry_delay(kept.repeats));
            kept.repeats = kept.repeats.saturating_add(1);
        }
    }
}

#[cfg(test)]
#[path = "work_cache_tests.rs"]
mod work_cache_tests;
