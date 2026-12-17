use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use tokio::time::Instant;

use super::binding::{BindingEvent, BindingLog};
use super::pieces::{Derived, PieceWork, UnitDeriver};
use super::restart_end::VerifiedEnd;
use super::rotation::{Sources, retained_capture::owe_end};
use crate::services::tui_o::shadow::capture::{Fingerprint, SourceCapture};
use crate::services::tui_o::shadow::{CaptureOutcome, CaptureSource, MAX_READ_BYTES, UnitKind};
use crate::services::tui_o::store::spool::{Cursor, source_key};

pub fn replay_ended_body(
    event: &BindingEvent,
    history: &[BindingEvent],
    cursor: &Cursor,
    (start, snapshot): (u64, &Fingerprint),
    version: u32,
    ends: Vec<VerifiedEnd>,
    deadline: Instant,
) -> Option<Vec<PieceWork>> {
    let source = &cursor.source;
    let (len, stored) = (snapshot.len, cursor.captured_through);
    if start.max(stored) > len {
        return None;
    }
    let cuts: BTreeMap<_, _> = ends
        .iter()
        .map(|end| (end.cutoff, end.end_id.clone()))
        .collect();
    let mut boundaries = BTreeSet::from([start, stored, len]);
    boundaries.extend(cuts.keys().copied());
    let mut capture = SourceCapture::open(source.clone(), 0).ok()?;
    let mut deriver = UnitDeriver::new(event.channel_id, event.provider);
    deriver
        .restart_projection()
        .install_verified(ends, source)?;
    let mut sources = Sources::new(event.channel_id, event.provider, Arc::new(BindingLog));
    let key = source_key(source);
    let scope = (source, key.as_str());
    let context = (version, Some(history));
    let mut owed = VecDeque::new();
    let mut body = Vec::new();
    for boundary in boundaries {
        if boundary > len || Instant::now() >= deadline {
            return None;
        }
        while capture.read_through() < boundary {
            let before = capture.read_through();
            let CaptureOutcome::Batch(batch) =
                capture.poll((boundary - before).min(MAX_READ_BYTES))
            else {
                return None;
            };
            if capture.read_through() <= before || Instant::now() >= deadline {
                return None;
            }
            for record in &batch.records {
                sources.owe_frame(&mut deriver, &mut owed, scope, record, context);
            }
            drain_body(&mut owed, &mut body, boundary > start)?;
        }
        if capture.captured_through() != boundary {
            let verified = deriver
                .restart_projection()
                .tail(source, capture.captured_through());
            let tail = capture.take_tail(snapshot).ok()?;
            let origin = match verified {
                Some((record, origin)) if tail == *record => Some(origin),
                None if boundary == len && !cuts.contains_key(&boundary) => None,
                _ => return None,
            };
            sources.owe_tail(&mut deriver, &mut owed, scope, &tail, (context, origin));
        }
        if boundary == stored && capture.prefix_hash() != cursor.prefix_hash {
            return None;
        }
        if let Some(id) = cuts.get(&boundary) {
            owe_end(&mut deriver, &mut owed, scope, boundary);
            if !deriver.restart_projection().applied.contains(id) {
                return None;
            }
        }
        drain_body(&mut owed, &mut body, boundary > start)?;
    }
    (Instant::now() < deadline
        && capture.fingerprint().as_ref().ok() == Some(snapshot)
        && Fingerprint::path(source).as_ref().ok() == Some(snapshot))
    .then_some(body)
}

fn drain_body(
    work: &mut VecDeque<Derived>,
    body: &mut Vec<PieceWork>,
    after_start: bool,
) -> Option<()> {
    for item in work.drain(..) {
        match item {
            Derived::Blocked { .. } => return None,
            Derived::Piece(piece) if after_start && piece.unit_key.kind == UnitKind::Body => {
                body.push(piece);
            }
            _ => {}
        }
    }
    Some(())
}
