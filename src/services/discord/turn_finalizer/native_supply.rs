use crate::services::tui_o::shadow::{ShadowProvider, SourceId, capture::same_file};
use crate::services::tui_o::writer::{
    binding::{BindingEvent, BindingEvents, BindingRecord, BindingTarget},
    input_facts::native::Observation,
    input_notices::NoticeOrigin,
};

#[path = "native_completion.rs"]
pub mod native_completion;
#[path = "native_terminal.rs"]
pub mod native_terminal;
#[path = "native_binding.rs"]
pub(in crate::services::discord) mod source_binding;

fn receipt_link(event: &BindingEvent) -> Option<(&SourceId, &SourceId)> {
    event.source_refresh().or_else(|| match &event.record {
        BindingRecord::Bound {
            old: Some(old),
            new: BindingTarget::Source(new),
            parent_hint: None,
            ..
        } if event.provider == ShadowProvider::Claude && old == new => Some((old, new)),
        _ => None,
    })
}

pub(in crate::services::discord::turn_finalizer) fn check_origin(
    bindings: &dyn BindingEvents,
    provider: &crate::domain::provider::ProviderKind,
    channel: u64,
    origin: &NoticeOrigin,
) -> Result<Vec<u64>, String> {
    let snapshot = bindings.binding_events_snapshot(channel)?;
    let events = snapshot.events();
    let scoped = |event: &BindingEvent| {
        event.channel_id == channel
            && matches!(
                (event.provider, provider.as_str()),
                (ShadowProvider::Claude, "claude") | (ShadowProvider::Codex, "codex")
            )
            && event.tmux_session == origin.logical_session
            && event.execution_nonce == origin.execution_nonce
    };
    let mut history = events.iter().rev().filter(|row| {
        row.tmux_session == origin.logical_session
            && !matches!(row.record, BindingRecord::Rejected { closes: None, .. })
    });
    let mut event = history
        .find(|row| row.seq == origin.binding_seq && scoped(row))
        .ok_or("native binding missing")?;
    let named = event.resolved_source(events)?.filter(|(_, seq)| {
        *seq == event.seq || events.iter().any(|row| row.seq == *seq && scoped(row))
    });
    if origin.binding_seq == 0
        || origin.logical_session.is_empty()
        || origin.execution_nonce.is_empty()
        || named.map(|(source, _)| source) != Some(&origin.record.source)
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
    'links: while let Some((old, new)) = receipt_link(event) {
        if !same_file(old, new) {
            return Err("native source refresh changed physical identity".into());
        }
        let mut prior = |before| history.next().filter(|row| row.seq < before && scoped(row));
        let Some(mut row) = prior(event.seq) else {
            break;
        };
        while matches!(&row.record, BindingRecord::Bound {
            new: BindingTarget::Pending { payload_session_id, .. }, ..
        } if !payload_session_id.is_empty() && payload_session_id != &old.session_id)
        {
            let Some(next) = prior(row.seq) else {
                break 'links;
            };
            row = next;
        }
        event = match &row.record {
            BindingRecord::Bound {
                new: BindingTarget::Source(source),
                ..
            } if source == old => row,
            BindingRecord::Resolved {
                resolves_seq,
                source,
            } if source == old => {
                let Some(mut pending) = prior(row.seq) else {
                    break;
                };
                while pending.seq > *resolves_seq
                    && matches!(&pending.record,
                        BindingRecord::Bound { old: Some(old), new: BindingTarget::Source(new), evidence, .. }
                        if old == new && !evidence.reclaims)
                {
                    let Some(next) = prior(pending.seq) else {
                        break 'links;
                    };
                    pending = next;
                }
                if pending.seq != *resolves_seq
                    || !matches!(&pending.record, BindingRecord::Bound {
                        new: BindingTarget::Pending { payload_session_id, .. }, ..
                    } if payload_session_id == &source.session_id)
                    || pending.resolved_source(events)? != Some((source, row.seq))
                {
                    break;
                }
                pending
            }
            _ => break,
        };
        ordinals.push(event.seq);
    }
    Ok(ordinals)
}

pub(in crate::services::discord::turn_finalizer) fn check_target(
    target: &crate::domain::human_input::native_source::SourceTarget,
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
    current_target: &crate::domain::human_input::native_source::SourceTarget,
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
        Disposition::Executed | Disposition::Failed | Disposition::Cancelled => {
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
