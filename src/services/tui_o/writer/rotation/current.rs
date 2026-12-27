use super::{BindingEvent, BindingRecord, BindingTarget, Logged, SourceId, bound_source};

pub(super) enum Current {
    Known(SourceId),
    Unknown,
}

impl Current {
    pub(super) fn of(logged: Option<&Logged>, checkpoint: Option<u64>) -> Self {
        let Some(((raw, named), checkpoint)) = logged.zip(checkpoint) else {
            return Self::Unknown;
        };
        if checkpoint > raw.last().map_or(0, |event| event.seq) {
            return Self::Unknown;
        }
        if raw
            .iter()
            .enumerate()
            .any(|(index, event)| event.seq != index as u64 + 1)
        {
            return Self::Unknown;
        }
        let mut current = None;
        for event in named {
            match bound_target(raw, event, named) {
                BoundTarget::Source(source) => current = Some(source.clone()),
                BoundTarget::Waiting if event.seq > checkpoint => return Self::Unknown,
                BoundTarget::Skipped | BoundTarget::Waiting => {}
            }
        }
        current.map_or(Self::Unknown, Self::Known)
    }

    pub(super) fn historical(&self, source: &SourceId) -> bool {
        matches!(self, Self::Known(current) if current != source)
    }
}

pub(super) enum BoundTarget<'a> {
    Source(&'a SourceId),
    Skipped,
    Waiting,
}

impl BindingEvent {
    pub(super) fn bound_targets<'a>(
        &'a self,
        events: &'a [BindingEvent],
    ) -> impl DoubleEndedIterator<Item = &'a SourceId> {
        let pending = match &self.record {
            BindingRecord::Bound {
                new: BindingTarget::Pending { .. },
                ..
            } => events,
            _ => &[],
        };
        let resolved = pending.iter().filter_map(move |later| match &later.record {
            BindingRecord::Resolved {
                resolves_seq,
                source,
            } if *resolves_seq == self.seq => Some(source),
            _ => None,
        });
        bound_source(self).into_iter().chain(resolved)
    }
}

pub(super) fn bound_target<'a>(
    raw: &[BindingEvent],
    event: &'a BindingEvent,
    named: &'a [BindingEvent],
) -> BoundTarget<'a> {
    if !matches!(event.record, BindingRecord::Bound { .. }) {
        return BoundTarget::Skipped;
    }
    if let Some(source) = event.bound_targets(named).next_back() {
        return BoundTarget::Source(source);
    }
    let skipped = raw
        .iter()
        .find(|row| row.seq == event.seq)
        .is_some_and(|pending| {
            raw.iter().any(|later| {
                later.supersedes_pending(pending)
                    || matches!(&later.record, BindingRecord::Rejected { closes: Some(seq), .. }
                    if *seq == pending.seq && later.seq > pending.seq)
            })
        });
    if skipped {
        BoundTarget::Skipped
    } else {
        BoundTarget::Waiting
    }
}
