//! Record settlement removes only proven non-notice debt, independently of current pane liveness.
use super::*;
use crate::services::discord::session_notice::input_notice;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::store::ledger::LedgerEntry;
use crate::services::tui_o::store::ledger::input_notices::{
    NoticeEntry, NoticeEvidence, RecordId, Settled, Settlement,
};
use crate::services::tui_o::writer::binding::{BindingEvent, BindingRecord, BindingTarget};
use sha2::Digest;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Binding events read by `boundary`, so a test can bound its work by the history length.
    pub(super) static HISTORY_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn visit(events: &[BindingEvent]) -> impl Iterator<Item = &BindingEvent> {
    events.iter().inspect(|_| {
        #[cfg(any(test, feature = "test-support"))]
        HISTORY_VISITS.with(|v| v.set(v.get() + 1));
    })
}

/// The channel's binding history read once: each Pending's sole `Resolved` and the logical
/// session's `Bound` seqs, so a candidate's succession is decided without rescanning the log.
struct History<'a> {
    /// `None` marks a Pending named by more than one `Resolved`.
    resolved: HashMap<u64, Option<&'a BindingEvent>>,
    /// Seqs of the logical session's `Bound` events, ascending.
    session_bounds: Vec<u64>,
}

impl<'a> History<'a> {
    fn bound(&self, event: &'a BindingEvent) -> Option<(&'a SourceId, u64)> {
        let BindingRecord::Bound { new, .. } = &event.record else {
            return None;
        };
        match new {
            BindingTarget::Source(source) => Some((source, event.seq)),
            BindingTarget::Pending {
                payload_session_id,
                payload_transcript_path,
            } => {
                let resolved = (*self.resolved.get(&event.seq)?)?;
                let BindingRecord::Resolved { source, .. } = &resolved.record else {
                    return None;
                };
                // Every event passed here is in the logical session, so the next session Bound
                // after the Pending is the only one that could fall before its Resolved.
                let later = self.session_bounds.partition_point(|seq| *seq <= event.seq);
                if resolved.seq <= event.seq
                    || resolved.channel_id != event.channel_id
                    || resolved.provider != event.provider
                    || resolved.tmux_session != event.tmux_session
                    || resolved.execution_nonce != event.execution_nonce
                    || source.session_id != *payload_session_id
                    || source.path != *payload_transcript_path
                    || self
                        .session_bounds
                        .get(later)
                        .is_some_and(|seq| *seq < resolved.seq)
                {
                    return None;
                }
                Some((source, resolved.seq))
            }
        }
    }
}

pub(super) fn boundary(
    events: &[BindingEvent],
    origin: &super::super::input_notices::NoticeOrigin,
) -> Option<u64> {
    let mut original = None;
    let mut history = History {
        resolved: HashMap::new(),
        session_bounds: Vec::new(),
    };
    let mut mixed = false;
    for event in visit(events) {
        if original.is_none() && event.seq == origin.binding_seq {
            original = Some(event);
        }
        match &event.record {
            BindingRecord::Resolved { resolves_seq, .. } => {
                history
                    .resolved
                    .entry(*resolves_seq)
                    .and_modify(|sole| *sole = None)
                    .or_insert(Some(event));
            }
            BindingRecord::Bound { .. } if event.tmux_session == origin.logical_session => {
                history.session_bounds.push(event.seq);
            }
            _ => {}
        }
        // Every event matches the original's channel and provider iff every event matches
        // the first one's, since the original is one of them.
        mixed |= events
            .first()
            .is_some_and(|f| event.channel_id != f.channel_id || event.provider != f.provider);
    }
    let original = original?;
    history.session_bounds.sort_unstable();
    if original.tmux_session != origin.logical_session
        || original.provider != ShadowProvider::Claude
        || original.execution_nonce != origin.execution_nonce
        || mixed
        || history.bound(original)?.0 != &origin.record.source
    {
        return None;
    }
    for event in visit(events)
        .filter(|e| e.seq > origin.binding_seq && e.tmux_session == origin.logical_session)
    {
        if let BindingRecord::Bound { old: Some(old), .. } = &event.record
            && old == &origin.record.source
            && let Some((source, seq)) = history.bound(event)
            && source != old
        {
            return Some(seq);
        }
    }
    None
}

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink, B: BindingEvents> Actor<P, L, A, B> {
    pub(super) fn changed_notices(
        &mut self,
        native: Option<&super::native_input::NativePort>,
    ) -> HashSet<RecordId> {
        let mut cache = std::mem::take(&mut self.writer.notice_cache);
        let owners = std::mem::take(&mut self.writer.notice_owners);
        #[cfg(unix)]
        if let Some(native) = native {
            cache.use_channel(native.inner.work_stamp());
        }
        #[cfg(not(unix))]
        let _ = native;
        let selected = cache.select(self.writer.store(), &owners);
        self.writer.notice_owners = owners;
        self.writer.notice_cache = cache;
        let mut pending = std::mem::take(&mut self.writer.notice_pending);
        let ledger = self.writer.store().ledger();
        let state = ledger.input_notices();
        pending.retain(|id, _| {
            state
                .evidence
                .get(id)
                .is_some_and(|e| !state.terminal(ledger, id, e))
        });
        self.writer.notice_pending = pending;
        selected
    }

    pub(super) fn settle_notice(&mut self, evidence: &NoticeEvidence) -> bool {
        if evidence
            .unit_key
            .as_ref()
            .is_some_and(|key| self.writer.store().ledger().latest_piece(key, 0).is_some())
        {
            return false;
        }
        let Some(prompt) = evidence.prompt.as_deref() else {
            return false;
        };
        let absorbed = evidence.is_absorbed_remove();
        let digest = hex::encode(sha2::Sha256::digest(prompt.as_bytes()));
        let (proof, expired_after) = if input_notice::input_notice_content(prompt).is_none()
            && crate::services::tui_o::store::ledger::input_notices::policy_proven(prompt)
        {
            (
                Settled::Policy {
                    prompt_sha256: digest,
                },
                None,
            )
        } else {
            if self.writer.native_notices.is_some()
                || !super::super::input_notices::legacy_notice_reader()
            {
                return false;
            }
            let (Some(origin), Some(key)) =
                (evidence.origin.as_deref(), evidence.unit_key.as_ref())
            else {
                return false;
            };
            let owners = &self.writer.notice_owners;
            let owner = if absorbed {
                owners.absorbed_owner(origin, prompt)
            } else {
                let command_row_uuid = evidence.command_row_uuid();
                let receipt_uuid = command_row_uuid.as_deref().unwrap_or(&key.native_key);
                owners.owned_proof(origin, receipt_uuid, prompt)
            };
            let Some(owner) = owner else {
                return false;
            };
            let expired = self
                .bindings
                .binding_history(self.writer.channel())
                .ok()
                .and_then(|events| boundary(&events, origin));
            (
                Settled::Owned {
                    origin: Box::new(origin.clone()),
                    native_key: key.native_key.clone(),
                    prompt_sha256: digest,
                    owner,
                },
                expired,
            )
        };
        let consumes = absorbed && matches!(proof, Settled::Owned { .. });
        let settled = self
            .writer
            .record(LedgerEntry::InputNotice {
                entry: Box::new(NoticeEntry::Settled {
                    record: evidence.record.clone(),
                    settlement: Box::new(Settlement {
                        proof,
                        expired_after,
                    }),
                }),
            })
            .is_ok();
        if settled {
            let record = &evidence.record;
            self.writer
                .notice_pending
                .remove(&(record.source.clone(), record.start, record.end));
        }
        if settled && consumes {
            let source = &evidence.record.source;
            self.writer.notice_owners.reevaluate_source(source);
            self.writer.notice_cache.reevaluate_source(source);
        }
        settled
    }
}
