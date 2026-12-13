use super::binding::{BindingEvent, BindingRecord, BindingTarget};
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};

#[derive(Debug, thiserror::Error)]
#[error("{detail}")]
pub struct Refused {
    pub hold: Hold,
    detail: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Hold {
    Binding,
    Final,
}

impl Refused {
    pub(super) fn new(hold: Hold, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        Self { hold, detail }
    }
}

impl From<Refused> for String {
    fn from(refused: Refused) -> Self {
        refused.detail
    }
}

/// Whether `later` supersedes `pending` as the writer drops it, never to resolve it: a hook on the
/// pane adopting another session, a later Pending, or a prompt of its own session it outlived.
pub(crate) fn supersedes(pending: &BindingEvent, later: &BindingEvent) -> bool {
    let same_pane = later.tmux_session == pending.tmux_session;
    let claude = later.provider == ShadowProvider::Claude;
    let BindingRecord::Bound {
        old, new, evidence, ..
    } = &later.record
    else {
        return false;
    };
    if later.seq <= pending.seq || !same_pane || !claude {
        return false;
    }
    let source = match new {
        BindingTarget::Pending { .. } => return true,
        BindingTarget::Source(source) => source,
    };
    let moved = old
        .as_ref()
        .is_none_or(|old| old.session_id != source.session_id);
    // The writer's own fold judged the prompt reclaim; O follows that one judgment.
    let reclaims = evidence.reclaims;
    !evidence.hook_event.is_empty() && (moved || reclaims)
}

/// The sources a binding log names: every bound one in seq order, and those only named as an old
/// or parent source. A bind still pending refuses the log; a superseded one does not.
pub fn logged(events: &[BindingEvent]) -> Result<(Vec<&SourceId>, Vec<&SourceId>), Refused> {
    let (mut bound, mut named, mut pending) = (Vec::new(), Vec::new(), Vec::<&BindingEvent>::new());
    for event in events {
        match &event.record {
            BindingRecord::Bound {
                old,
                new,
                parent_hint,
                ..
            } => {
                named.extend(old.iter().chain(parent_hint));
                match new {
                    BindingTarget::Source(source) => {
                        pending.retain(|waiting| !supersedes(waiting, event));
                        bound.push(source);
                    }
                    BindingTarget::Pending { .. } => {
                        pending.retain(|waiting| !supersedes(waiting, event));
                        pending.push(event);
                    }
                }
            }
            BindingRecord::Resolved {
                resolves_seq,
                source,
            } => {
                pending.retain(|waiting| waiting.seq != *resolves_seq);
                bound.push(source);
            }
            BindingRecord::Rejected { closes, .. } => {
                pending.retain(|waiting| Some(waiting.seq) != *closes);
            }
        }
    }
    if let Some(seq) = pending.iter().map(|waiting| waiting.seq).min() {
        return Err(Refused::new(
            Hold::Binding,
            format!("bind {seq} is still pending"),
        ));
    }
    if bound.is_empty() {
        return Err(Refused::new(Hold::Final, "no source is bound"));
    }
    named.retain(|source| !bound.contains(source));
    Ok((bound, named))
}


#[cfg(test)]
#[path = "adoption_terminal_tests.rs"]
mod terminal_tests;
