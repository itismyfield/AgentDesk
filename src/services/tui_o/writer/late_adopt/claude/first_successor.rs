//! First adoption after a confirmed end left no Legacy output to hand over.

use super::{prefix, takeover_binding};
use crate::services::tui_o::channel_policy::Candidate;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::store::OStore;
use crate::services::tui_o::writer::adoption;
use crate::services::tui_o::writer::binding::{
    BindingCause, BindingEvent, BindingRecord, BindingTarget,
};
use crate::services::tui_o::writer::rotation::bound_source;
use crate::services::tui_prompt_dedupe::binding_context::stable_host_identity;

#[derive(PartialEq, Eq)]
pub(in crate::services::tui_o::writer::late_adopt) struct Proof {
    old: BindingEvent,
    next: BindingEvent,
    source: SourceId,
}

impl Proof {
    pub(in crate::services::tui_o::writer::late_adopt) fn read(
        store: &OStore,
        candidate: &Candidate,
        channel: u64,
        events: &[BindingEvent],
        sends: (u64, u64),
    ) -> Option<Self> {
        if sends != (0, 0)
            || candidate.child_surface().is_some()
            || events.iter().any(|event| {
                event.channel_id != channel || event.provider != ShadowProvider::Claude
            })
            || store.has_channel_dir(channel)
        {
            return None;
        }
        let (bound, named_only) = adoption::logged(events).ok()?;
        let (current, earlier) = bound.split_last()?;
        let old_source = *earlier.first()?;
        if !named_only.is_empty()
            || earlier
                .iter()
                .any(|source| source != current && *source != old_source)
            || old_source.path == current.path
            || old_source.session_id.is_empty()
            || old_source.session_id == current.session_id
            || (old_source.dev, old_source.ino) == (current.dev, current.ino)
        {
            return None;
        }
        let old = events
            .iter()
            .rev()
            .find(|event| bound_source(event) == Some(old_source))?;
        let (source, seq) = takeover_binding(events, old.seq)?;
        let next = events.iter().find(|event| event.seq == seq)?;
        let launch = match &next.record {
            BindingRecord::Resolved { resolves_seq, .. } => {
                events.iter().find(|event| match &event.record {
                    BindingRecord::Bound {
                        new:
                            BindingTarget::Pending {
                                payload_session_id,
                                payload_transcript_path,
                            },
                        ..
                    } => {
                        event.seq == *resolves_seq
                            && *payload_session_id == source.session_id
                            && *payload_transcript_path == source.path
                    }
                    _ => false,
                })?
            }
            _ => next,
        };
        let BindingRecord::Bound {
            old: Some(previous),
            cause: BindingCause::Startup | BindingCause::Clear,
            parent_hint: None,
            ..
        } = &launch.record
        else {
            return None;
        };
        if old.execution_nonce.is_empty()
            || next.execution_nonce.is_empty()
            || next.execution_nonce == old.execution_nonce
            || previous != old_source
            || events.iter().any(|event| {
                event.tmux_session != old.tmux_session
                    || event.execution_nonce.as_str()
                        != if event.seq < launch.seq {
                            old.execution_nonce.as_str()
                        } else {
                            next.execution_nonce.as_str()
                        }
            })
            || launch.seq <= old.seq
            || super::thread::is_protected(events)
        {
            return None;
        }
        let host = stable_host_identity();
        let ended = store
            .first_claude_ends(channel, host.as_deref())
            .ok()?
            .iter()
            .any(|end| {
                end.channel == channel
                    && end.provider == "claude"
                    && end.tmux_session == old.tmux_session
                    && end.execution_nonce == old.execution_nonce
                    && end.source == *old_source
                    && end.host == host
                    && (old.seq..launch.seq).contains(&end.binding_seq)
                    && end.ended_at <= launch.committed_at
            });
        (ended && prefix::ended_without_output(old_source)).then(|| Self {
            old: old.clone(),
            next: next.clone(),
            source,
        })
    }

    pub(in crate::services::tui_o::writer::late_adopt) fn after(&self) -> u64 {
        self.old.seq
    }

    pub(in crate::services::tui_o::writer::late_adopt) fn bound(&self) -> (SourceId, u64) {
        (self.source.clone(), self.next.seq)
    }

    pub(in crate::services::tui_o::writer::late_adopt) fn still_holds(
        &self,
        store: &OStore,
        candidate: &Candidate,
        channel: u64,
        events: &[BindingEvent],
        sends: (u64, u64),
    ) -> bool {
        Self::read(store, candidate, channel, events, sends).as_ref() == Some(self)
    }
}
