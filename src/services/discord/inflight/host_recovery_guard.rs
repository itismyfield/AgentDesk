//! Host witnesses an inflight row and the `.host_kind` marker give the session
//! target resolver. Unknown on-disk values stay unreadable, never absent.

use crate::services::session_host::{HostKindMarker, HostWitness};

pub(in crate::services::discord) fn marker_witness(marker: HostKindMarker) -> HostWitness {
    match marker {
        HostKindMarker::Absent => HostWitness::Absent,
        HostKindMarker::Known(kind) => HostWitness::Known { kind, target: None },
        HostKindMarker::Unrecognized(raw) => HostWitness::Unrecognized(raw),
        HostKindMarker::ReadFailed(error) => HostWitness::ReadFailed(error),
    }
}
