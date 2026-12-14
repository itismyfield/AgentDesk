//! Restores applied binding relations without changing source boundaries or manufacturing proof.

use std::collections::BTreeMap;

use super::binding::{BindingEvent, BindingRecord, BindingTarget};
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::store::rotation::Successor;
use crate::services::tui_o::store::spool::source_key;

pub(super) fn validate(
    events: &[BindingEvent],
    checkpoint: u64,
    channel: u64,
) -> Result<(), super::WriterAlarm> {
    for (expected, event) in (1..).zip(events.iter().take_while(|e| e.seq <= checkpoint)) {
        if event.seq != expected {
            return Err(super::WriterAlarm::BindingGap {
                expected,
                found: event.seq,
            });
        }
        if event.channel_id != channel {
            return Err(super::WriterAlarm::Halted {
                detail: "historical binding names another channel".into(),
            });
        }
    }
    Ok(())
}

pub(super) fn fold(
    events: &[BindingEvent],
    checkpoint: u64,
) -> BTreeMap<String, (&SourceId, Successor)> {
    let applied = &events[..events.partition_point(|event| event.seq <= checkpoint)];
    let mut hops = BTreeMap::new();
    for event in applied {
        let BindingRecord::Bound { old, .. } = &event.record else {
            continue;
        };
        let Ok(Some((new, _))) = resolved(event, applied) else {
            continue;
        };
        hops.remove(&source_key(new));
        if let Some(old) = old.as_ref().filter(|old| *old != new) {
            hops.insert(
                source_key(old),
                (
                    old,
                    Successor {
                        source: new.clone(),
                        seq: Some(event.seq),
                        tmux_session: Some(event.tmux_session.clone()),
                        drain_to: None,
                        proof: None,
                        replaced_by: None,
                    },
                ),
            );
        }
    }
    hops
}

pub(super) fn resolved<'a>(
    event: &'a BindingEvent,
    events: &'a [BindingEvent],
) -> Result<Option<(&'a SourceId, u64)>, &'static str> {
    let BindingRecord::Bound { new, .. } = &event.record else {
        return Ok(None);
    };
    if let BindingTarget::Source(source) = new {
        return Ok(Some((source, event.seq)));
    }
    let mut settled = events.iter().filter(|later| match &later.record {
        BindingRecord::Resolved { resolves_seq, .. } => *resolves_seq == event.seq,
        BindingRecord::Rejected { closes, .. } => *closes == Some(event.seq),
        _ => false,
    });
    let later = settled.next().ok_or("binding resolution missing")?;
    if settled.next().is_some() || later.seq <= event.seq {
        return Err("binding resolution ambiguous");
    }
    match &later.record {
        BindingRecord::Resolved { source, .. }
            if later.tmux_session == event.tmux_session
                && later.execution_nonce == event.execution_nonce =>
        {
            Ok(Some((source, later.seq)))
        }
        BindingRecord::Rejected { .. } => Ok(None),
        _ => Err("binding resolution ambiguous"),
    }
}
