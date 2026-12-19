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
    provider: &crate::domain::provider::ProviderKind,
    channel: u64,
    origin: &NoticeOrigin,
) -> Result<Vec<u64>, String> {
    use crate::services::tui_o::shadow::{ShadowProvider, capture::same_file};
    let events = bindings.binding_events_since(channel, 0)?;
    let scoped = |event: &crate::services::tui_o::writer::binding::BindingEvent| {
        event.channel_id == channel
            && matches!(
                (event.provider, provider.as_str()),
                (ShadowProvider::Claude, "claude") | (ShadowProvider::Codex, "codex")
            )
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
