//! Restores applied binding relations without changing source boundaries or manufacturing proof.

use std::collections::BTreeMap;

use super::binding::{BindingEvent, BindingRecord};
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
        let Ok(Some((new, _))) = event.resolved_source(applied) else {
            continue;
        };
        hops.remove(&source_key(new));
        if let Some(old) = old.as_ref().filter(|old| *old != new) {
            hops.insert(
                source_key(old),
                (
                    old,
                    Successor {
                        seq: Some(event.seq),
                        tmux_session: Some(event.tmux_session.clone()),
                        ..new.clone().into()
                    },
                ),
            );
        }
    }
    hops
}
