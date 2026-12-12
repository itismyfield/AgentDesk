//! A fresh O writer poll confirms delivery through a source boundary.

use poise::serenity_prelude::ChannelId;
use std::{path::Path, time::Duration};

const OWED_READ_LIMIT: Duration = Duration::from_secs(3);

pub enum ODeliveryError {
    Pending(String),
    Unknown(String),
}

/// O, asked after the native end was read, owes nothing and captured that source through it.
pub async fn o_delivered_through(
    channel: ChannelId,
    path: &Path,
    end: u64,
) -> Result<(), ODeliveryError> {
    let readiness = crate::services::tui_o::writer::host::process_readiness();
    let Some(owed) = readiness
        .undelivered_after(channel.get(), OWED_READ_LIMIT)
        .await
    else {
        let hosted = readiness.undelivered(channel.get()).is_some();
        return Err(ODeliveryError::Unknown(format!(
            "o_unanswered:hosted={hosted}"
        )));
    };
    let drained = owed.owed == owed.notice_owed
        && owed.prepared == 0
        && owed.unsealed == 0
        && owed.uncaptured == 0
        && owed.binding_pending == 0
        && owed.verified_work == 0
        && owed.posting == 0;
    if !drained {
        return Err(ODeliveryError::Pending(format!(
            "o_owes:owed={} prepared={} unsealed={} uncaptured={} binding_pending={} \
             verified_work={} posting={} notice_owed={}",
            owed.owed,
            owed.prepared,
            owed.unsealed,
            owed.uncaptured,
            owed.binding_pending,
            owed.verified_work,
            owed.posting,
            owed.notice_owed
        )));
    }
    let source = owed
        .captured
        .iter()
        .find(|(captured, _)| same_source(captured, path));
    match source {
        Some((_, through)) if *through >= end => Ok(()),
        Some((_, through)) => Err(ODeliveryError::Pending(format!(
            "o_capture_behind:{through}<{end}"
        ))),
        None => Err(ODeliveryError::Unknown(format!(
            "o_source_unbound:sources={}",
            owed.captured.len()
        ))),
    }
}

fn same_source(left: &Path, right: &Path) -> bool {
    left == right
        || matches!(
            (left.canonicalize(), right.canonicalize()),
            (Ok(left), Ok(right)) if left == right
        )
}

#[cfg(unix)]
pub(super) fn physical_delivery(
    root: &Path,
    end: &crate::services::tui_o::store::restart_end::RestartEnd,
    bytes: &[u8],
    mut offset: u64,
) -> Option<crate::services::discord::inflight::removal::custody_notice::output_replay::Verdict> {
    use super::super::inflight::removal::custody_notice::output_replay::{Verdict, proof};
    use crate::services::tui_o::shadow::{CapturedRecord, IDENTITY_VERSION, UnitKind};
    use crate::services::tui_o::store::delivery_evidence::source_for_turn;
    use crate::services::tui_o::writer::pieces::{Derived, UnitDeriver};
    use crate::services::tui_o::writer::reply_anchor::ReplyRef;
    use sha2::{Digest, Sha256};
    let (channel, source) = (end.channel, &end.source);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    let (cursor, version) = source_for_turn(
        root,
        channel,
        &source.path,
        (source.dev, source.ino),
        (offset, end.cutoff),
        Some(IDENTITY_VERSION),
        deadline,
    )?;
    let captured = bytes.get(..cursor.captured_through as usize)?;
    if cursor.retired || hex::encode(Sha256::digest(captured)) != cursor.prefix_hash {
        return None;
    }
    let mut deriver = UnitDeriver::new(channel, end.provider);
    let mut work = Vec::new();
    let turn = bytes.get(offset as usize..end.cutoff as usize)?;
    for line in turn.split_inclusive(|b| *b == b'\n') {
        let start = offset;
        offset += line.len() as u64;
        let record = CapturedRecord {
            start,
            end: offset,
            line: line.strip_suffix(b"\n").unwrap_or(line).to_vec(),
        };
        work.extend(deriver.derive_with_version(&record, version));
    }
    work.extend(deriver.finish_unsealed());
    if work.iter().any(|w| matches!(w, Derived::Blocked { .. })) {
        return None;
    }
    let pieces = work.iter().filter_map(|w| match w {
        Derived::Piece(p) if p.unit_key.kind == UnitKind::Body => Some((
            &p.unit_key,
            p.index,
            p.payload.as_str(),
            matches!(p.reply, Some(ReplyRef::Thinking(_, true))),
        )),
        _ => None,
    });
    if pieces.clone().next().is_none() {
        return Some(Verdict::Posted);
    }
    proof(root, channel, pieces, deadline)
}
