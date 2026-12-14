use super::input_notices::NoticeOrigin;
use super::pieces::{Derived, PieceWork, UnitDeriver};
use crate::services::tui_o::shadow::{CapturedRecord, UnitKind};
use std::collections::HashSet;

pub fn physical_body_pieces(
    event: &super::binding::BindingEvent,
    cursor: &crate::services::tui_o::store::spool::Cursor,
    start: u64,
    snapshot: &crate::services::tui_o::shadow::capture::Fingerprint,
    version: u32,
    ends: Vec<super::restart_end::VerifiedEnd>,
    deadline: tokio::time::Instant,
) -> Option<Vec<PieceWork>> {
    use crate::services::tui_o::shadow::{
        CaptureOutcome, CaptureSource, MAX_READ_BYTES, SourceRange, capture::SourceCapture,
    };
    use tokio::time::Instant;

    let source = &cursor.source;
    let len = snapshot.len;
    if start > len || cursor.captured_through > len {
        return None;
    }
    let mut boundaries = std::collections::BTreeSet::from([cursor.captured_through, start, len]);
    let cuts: HashSet<_> = ends.iter().map(|end| end.cutoff).collect();
    if cuts.iter().any(|cutoff| *cutoff > len) {
        return None;
    }
    boundaries.extend(cuts.iter().copied());
    let mut capture = SourceCapture::open(source.clone(), 0).ok()?;
    let mut deriver = UnitDeriver::new(event.channel_id, event.provider);
    deriver
        .restart_projection()
        .install_verified(ends, source, start)?;
    let mut pieces = Vec::new();
    let mut derive = |deriver: &mut UnitDeriver, record: CapturedRecord| {
        if record.end <= start {
            return Some(());
        }
        if record.physical()
            && serde_json::from_slice::<serde_json::Value>(&record.line)
                .is_err_and(|error| error.is_eof())
        {
            deriver
                .restart_projection()
                .advance_bytes("parent", &record);
            return Some(());
        }
        let origin = || {
            Ok(NoticeOrigin {
                record: SourceRange {
                    source: source.clone(),
                    start: record.start,
                    end: record.end,
                },
                logical_session: event.tmux_session.clone(),
                binding_seq: event.seq,
                execution_nonce: event.execution_nonce.clone(),
            })
        };
        for work in deriver.derive_owed((source, "parent"), &record, version, origin) {
            match work {
                Derived::Blocked { .. } => return None,
                Derived::Piece(piece) if piece.unit_key.kind == UnitKind::Body => {
                    pieces.push(piece);
                }
                _ => {}
            }
        }
        Some(())
    };
    let mut end_pieces = Vec::new();
    for boundary in boundaries {
        while capture.read_through() < boundary {
            if Instant::now() >= deadline {
                return None;
            }
            let before = capture.read_through();
            let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES.min(boundary - before))
            else {
                return None;
            };
            if capture.read_through() <= before {
                return None;
            }
            for record in batch.records {
                derive(&mut deriver, record)?;
            }
        }
        if capture.captured_through() != boundary {
            let tail = deriver
                .restart_projection()
                .tail(source, capture.captured_through())?
                .0;
            let record = capture.take_tail(snapshot).ok()?;
            if record != *tail || record.end != boundary {
                return None;
            }
            derive(&mut deriver, record)?;
        }
        if boundary == cursor.captured_through && capture.prefix_hash() != cursor.prefix_hash {
            return None;
        }
        if boundary > start && cuts.contains(&boundary) {
            let ended = deriver
                .restart_projection()
                .take(source, "parent", boundary)?;
            for work in deriver.end_projection(&ended) {
                match work {
                    Derived::Blocked { .. } => return None,
                    Derived::Piece(piece) if piece.unit_key.kind == UnitKind::Body => {
                        end_pieces.push(piece);
                    }
                    _ => {}
                }
            }
        }
    }
    if Instant::now() >= deadline
        || capture.fingerprint().ok().as_ref() != Some(snapshot)
        || crate::services::tui_o::shadow::capture::Fingerprint::path(source)
            .ok()
            .as_ref()
            != Some(snapshot)
    {
        return None;
    }
    pieces.extend(end_pieces);
    Some(pieces)
}
