use super::binding::{BindingCause, BindingEvent};
use super::rotation::bound_source;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::store::rotation::Boundary;

pub(super) fn unread_before(
    log: Option<&[BindingEvent]>,
    seq: u64,
    source: &SourceId,
    attached: impl Fn(&SourceId) -> bool,
) -> bool {
    let Some(events) = log else {
        return true;
    };
    let earlier = events.iter().filter(|event| event.seq < seq);
    let mut unread = earlier.filter_map(bound_source).filter(|b| !attached(b));
    unread.any(|bound| {
        let unnamed = bound.session_id.is_empty() || source.session_id.is_empty();
        let session = bound.session_id == source.session_id || (unnamed && bound.ino == source.ino);
        session && bound.path == source.path
    })
}

pub(super) fn first_boundary(
    cause: BindingCause,
    parented: bool,
    unread: bool,
    handed_over: Option<u64>,
) -> Boundary {
    if let Some(from) = handed_over {
        return Boundary::Owed { from };
    }
    match (cause, parented) {
        _ if unread => Boundary::Pending {
            candidates: vec![0],
        },
        (BindingCause::Startup | BindingCause::Clear, _) => Boundary::Owed { from: 0 },
        (BindingCause::Unknown | BindingCause::SameSessionVerified, _) | (_, false) => {
            Boundary::Pending {
                candidates: vec![0],
            }
        }
        _ => Boundary::Undecided,
    }
}
