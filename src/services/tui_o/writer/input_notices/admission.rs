//! Final notice admission stays synchronous through prepare and the first POST poll.

use super::super::pieces::PieceWork;
use super::{NoticeOrigin, NoticeOwnership, observed_notice_attempt};
use crate::services::tui_input::human_frame::history;
use crate::services::tui_o::shadow::{SourceId, SourceRange, UnitKind, capture::same_file};
use crate::services::tui_o::store::ChannelStore;
use crate::services::tui_o::store::ledger::exclusion_reason::{
    INPUT_NOTICE_CLEAR, INPUT_NOTICE_MIGRATION_FLOOR, INPUT_NOTICE_SOURCE,
};
use crate::services::tui_o::store::ledger::{LedgerEntry, SettledCoord};
use crate::services::tui_prompt_dedupe::binding_events::{self as p5, BindingEvent, BindingTarget};
use crate::services::{discord::session_notice::input_notice, session_host};
use chrono::{DateTime, Utc};
use std::time::SystemTime;

mod refusal {
    #[derive(Debug, PartialEq, Eq)]
    pub enum NoticeRefusal {
        Busy,
        /// Neither the native receipt nor the prepared census proves ownership yet.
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
    owners: Option<&history::notice_owner::Batch>,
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
    let absorbed = evidence.is_absorbed_remove();
    let written_at = evidence.raw_record().and_then(super::evidence::written_at);
    let command_row_uuid = evidence.command_row_uuid();
    let receipt_uuid = command_row_uuid
        .as_deref()
        .unwrap_or(&piece.unit_key.native_key);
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
        let mut legacy_lookup = true;
        if let Some(lookup) = native {
            use super::ownership::NoticeOwner;
            match lookup(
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
                NoticeOwner::Unowned => legacy_lookup = false,
                NoticeOwner::Other => {}
            }
        }
        if legacy_lookup {
            if !super::legacy_notice_reader() {
                return Err(NoticeRefusal::OwnershipPending);
            }
            match observed_notice_attempt(
                &origin.logical_session,
                std::slice::from_ref(&prompt),
                &piece.unit_key.native_key,
                command_row_uuid.as_deref(),
                absorbed,
            )
            .map_err(withheld)?
            {
                NoticeOwnership::Known | NoticeOwnership::KnownCommand => {
                    return exclude(piece, store, record, coord, INPUT_NOTICE_SOURCE);
                }
                NoticeOwnership::Pending if absorbed => {
                    if !owners.is_some_and(|owners| owners.absorbed_unowned(origin, &prompt)) {
                        return Err(NoticeRefusal::OwnershipPending);
                    }
                }
                NoticeOwnership::Pending => {
                    match owners.map(|owners| owners.decision(origin, receipt_uuid, &prompt)) {
                        Some(history::notice_owner::Decision::Owned) => {
                            return exclude(piece, store, record, coord, INPUT_NOTICE_SOURCE);
                        }
                        Some(history::notice_owner::Decision::Unowned) => {}
                        Some(history::notice_owner::Decision::Pending(_)) | None => {
                            return Err(NoticeRefusal::OwnershipPending);
                        }
                    }
                }
                NoticeOwnership::Unowned => {}
            }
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
