//! Host witnesses an inflight row and the `.host_kind` marker give the session
//! target resolver. Unknown on-disk values stay unreadable, never absent.

use super::InflightTurnState;
use super::host_locator::PersistedHostLocator;
use crate::services::session_host::{HostKind, HostKindMarker, HostWitness, SessionTargetEvidence};

pub(in crate::services::discord) fn locator_witness(
    locator: Option<&PersistedHostLocator>,
) -> HostWitness {
    match locator {
        None => HostWitness::Absent,
        Some(PersistedHostLocator::Known(locator)) => HostWitness::Known {
            kind: locator.host_kind,
            target: match locator.host_kind {
                HostKind::Herdr => locator.pane.clone(),
                HostKind::Process => Some(locator.host_session_id.clone()),
            },
        },
        Some(PersistedHostLocator::Unknown(raw)) => HostWitness::Unrecognized(raw.to_string()),
    }
}

pub(in crate::services::discord) fn marker_witness(marker: HostKindMarker) -> HostWitness {
    match marker {
        HostKindMarker::Absent => HostWitness::Absent,
        HostKindMarker::Known(kind) => HostWitness::Known { kind, target: None },
        HostKindMarker::Unrecognized(raw) => HostWitness::Unrecognized(raw),
        HostKindMarker::ReadFailed(error) => HostWitness::ReadFailed(error),
    }
}

/// Adds what the inflight row carries without overwriting what the caller read.
/// A differing locator reads as unrecognized and a differing tmux name as a name conflict.
pub(in crate::services::discord) fn with_inflight_row(
    mut evidence: SessionTargetEvidence,
    row: &InflightTurnState,
) -> SessionTargetEvidence {
    let locator = locator_witness(row.host_locator.as_ref());
    evidence.inflight_locator = match evidence.inflight_locator {
        HostWitness::ReadFailed(_) => locator,
        earlier if earlier == locator => locator,
        earlier => HostWitness::Unrecognized(format!("{earlier:?} then {locator:?}")),
    };
    evidence.runtime_kind_unrecognized |= evidence
        .inflight_runtime_kind
        .is_some_and(|earlier| Some(earlier) != row.runtime_kind);
    evidence.inflight_runtime_kind = row.runtime_kind;
    evidence.runtime_kind_unrecognized |= row.runtime_kind_unknown_on_disk;
    match (&evidence.session_name, &row.tmux_session_name) {
        (None, name) => evidence.session_name = name.clone(),
        (Some(recorded), Some(name)) if recorded != name => {
            let detail = format!("{recorded} then {name}");
            evidence.name_conflict.get_or_insert(detail);
        }
        _ => {}
    }
    evidence
}
