use super::{BoundaryEvidence, LedgerState, NoticeOrigin, PieceOutcome, SourceId};
use crate::services::tui_o::size_estimate::map_bytes;

#[derive(Clone, Debug)]
pub(in crate::services::tui_o) struct LedgerBytes {
    pub pieces: usize,
    pub latest: usize,
    pub excluded: usize,
    pub gc: usize,
    pub resolved: usize,
    pub notices: usize,
}

impl LedgerState {
    pub(in crate::services::tui_o) fn estimated_bytes(&self) -> LedgerBytes {
        LedgerBytes {
            pieces: map_bytes(self.pieces.iter(), |(_, piece)| {
                let outcome = match &piece.outcome {
                    Some(PieceOutcome::Ambiguous(ids)) => {
                        size_of_val(ids.as_ref()) + ids.len() * size_of::<u64>()
                    }
                    Some(PieceOutcome::Unresolved(reason)) => {
                        size_of_val(reason.as_ref()) + reason.len()
                    }
                    _ => 0,
                };
                let notice = piece.notice_origin.as_deref().map_or(0, |origin| {
                    size_of::<NoticeOrigin>()
                        + source_heap_bytes(&origin.record.source)
                        + origin.logical_session.len()
                        + origin.execution_nonce.len()
                });
                size_of_val(piece.as_ref())
                    + if std::sync::Arc::strong_count(&piece.details) == 1 {
                        size_of_val(piece.details.as_ref())
                    } else {
                        0
                    }
                    + piece.unit_key.native_key.len()
                    + piece.nonce.as_ref().map_or(0, String::len)
                    + piece.payload.len()
                    + outcome
                    + notice
            }),
            latest: self.latest.serials.len() * size_of::<u64>(),
            excluded: self.excluded.estimated_bytes(),
            gc: map_bytes(self.gc.iter(), |(source, spans)| {
                source_heap_bytes(source) + spans.len() * size_of::<(u64, u64)>()
            }),
            resolved: map_bytes(self.resolved.iter(), |(source, (_, evidence))| {
                source_heap_bytes(source)
                    + evidence.as_deref().map_or(0, |evidence| {
                        size_of::<BoundaryEvidence>()
                            + evidence.candidate.pane.len()
                            + evidence.candidate.nonce.len()
                            + source_heap_bytes(&evidence.candidate.parent)
                            + evidence.prefix_hash.len()
                            + evidence.parent_hash.len()
                    })
            }),
            notices: map_bytes(self.input_notices.evidence.iter(), |(id, evidence)| {
                size_of_val(evidence.as_ref())
                    + source_heap_bytes(&id.0)
                    + evidence.raw_record().map_or(0, <[u8]>::len)
                    + evidence.payload.as_ref().map_or(0, String::len)
            }),
        }
    }
}

fn source_heap_bytes(source: &SourceId) -> usize {
    source.session_id.len() + source.path.as_os_str().len()
}
