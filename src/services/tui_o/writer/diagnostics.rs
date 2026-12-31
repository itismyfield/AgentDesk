use super::deliver::Step;
use super::pieces::{Derived, PieceWork};
use super::reply_anchor::ReplyRef;
use crate::services::tui_o::shadow::UnitKey;
use sha2::{Digest, Sha256};

pub(super) fn key_hash(key: &UnitKey) -> String {
    hex::encode(Sha256::digest(key.native_key.as_bytes()))
}

pub(super) fn piece(item: &Derived) -> Option<&PieceWork> {
    match item {
        Derived::Piece(piece) | Derived::Image(piece, _) => Some(piece),
        _ => None,
    }
}

fn coordinate(piece: &PieceWork) -> Option<(&str, u64, u64)> {
    if let Some(origin) = piece.notice_origin.as_deref() {
        let record = &origin.record;
        return Some((&record.source.session_id, record.start, record.end));
    }
    match piece.reply.as_ref()? {
        ReplyRef::At(at)
        | ReplyRef::Answer(Some(at), _)
        | ReplyRef::Progress(Some(at))
        | ReplyRef::Thinking(Some(at), _) => {
            Some((&at.source.session_id, at.range.start, at.range.end))
        }
        _ => None,
    }
}

pub(super) fn ready(piece: &PieceWork, incident: &str, ready: usize, prepared: Option<u64>) {
    let at = coordinate(piece);
    tracing::info!(
        channel = piece.unit_key.channel_id,
        obs = "writer_wait",
        incident,
        ready,
        prepared,
        unit_kind = ?piece.unit_key.kind,
        native_key_sha256 = %key_hash(&piece.unit_key),
        piece_index = piece.index,
        source_session = at.map(|at| at.0),
        record_start = at.map(|at| at.1),
        record_end = at.map(|at| at.2),
        "[tui_o] waiting_too_long ready piece"
    );
}

pub(super) fn drain(item: &Derived, branch: &str, step: Option<Step>) {
    if let Some(piece) = piece(item) {
        drain_piece(piece, branch, step);
    }
}

pub(super) fn drain_piece(piece: &PieceWork, branch: &str, step: Option<Step>) {
    let at = coordinate(piece);
    tracing::info!(
        channel = piece.unit_key.channel_id,
        obs = "writer_wait",
        unit_kind = ?piece.unit_key.kind,
        native_key_sha256 = %key_hash(&piece.unit_key),
        piece_index = piece.index,
        source_session = at.map(|at| at.0),
        record_start = at.map(|at| at.1),
        record_end = at.map(|at| at.2),
        first_drain_branch = branch,
        first_drain_step = ?step,
        "[tui_o] first drain held work"
    );
}

pub(super) fn before_prepare(piece: &PieceWork, branch: &str, step: Step) -> Step {
    if tracing::Span::current()
        .metadata()
        .is_some_and(|meta| meta.name() == "tui_o_first_drain")
    {
        drain_piece(piece, branch, Some(step));
    }
    step
}
