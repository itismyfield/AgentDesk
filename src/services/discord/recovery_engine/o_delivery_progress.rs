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
    o_delivered_through_source(channel, path, None, end).await
}

#[cfg(unix)]
pub(super) async fn o_delivered_through_file(
    channel: ChannelId,
    path: &Path,
    file: (u64, u64),
    end: u64,
) -> Result<(), ODeliveryError> {
    o_delivered_through_source(channel, path, Some(file), end).await
}

async fn o_delivered_through_source(
    channel: ChannelId,
    path: &Path,
    file: Option<(u64, u64)>,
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
    check_delivery(&owed, path, file, end)
}

fn check_delivery(
    owed: &crate::services::tui_o::writer::actor::Undelivered,
    path: &Path,
    file: Option<(u64, u64)>,
    end: u64,
) -> Result<(), ODeliveryError> {
    let source = owed.captured.iter().find(|(captured, identity, _)| {
        file.is_none_or(|expected| expected == *identity) && same_source(captured, path)
    });
    if file.is_some() && source.is_none() {
        return Err(ODeliveryError::Unknown(format!(
            "o_source_incarnation_unbound:sources={}",
            owed.captured.len()
        )));
    }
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
    match source {
        Some((_, _, through)) if *through >= end => Ok(()),
        Some((_, _, through)) => Err(ODeliveryError::Pending(format!(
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
use crate::services::tui_o::{
    shadow::{
        ShadowProvider, SourceBinding,
        capture::{Fingerprint, same_file},
    },
    store::delivery_evidence,
    writer::{
        binding::{BindingEvent, BindingEvents, BindingLog, BindingRecord, bound_source},
        input_facts::{InputFacts, PreparedPhysicalEnd},
        pieces::PieceWork,
        reply_anchor::ReplyRef,
        restart_end::durable_for_binding,
        rotation::retained_capture::replay_ended_body,
    },
};
#[cfg(unix)]
use tokio::time::Instant;

#[cfg(unix)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Body {
    Notice,
    Drained,
    Pending,
}

#[cfg(unix)]
pub(super) enum Proof {
    Terminal,
    Mixed,
    Delivery(Box<Delivery>),
}

#[cfg(unix)]
pub(super) struct Delivery {
    stamp: Fingerprint,
    binding: Option<BindingEvent>,
    pub(super) body: Body,
    pub(super) candidate: Option<PreparedPhysicalEnd>,
}

#[cfg(unix)]
fn current(history: &[BindingEvent]) -> Option<&BindingEvent> {
    history
        .iter()
        .rev()
        .find(|event| !matches!(event.record, BindingRecord::Rejected { .. }))
}

#[cfg(unix)]
impl Delivery {
    pub(super) fn is_current(&self, path: &Path) -> bool {
        std::fs::metadata(path)
            .and_then(|meta| Fingerprint::of(&meta))
            .is_ok_and(|now| now == self.stamp)
            && self.binding.as_ref().is_none_or(|event| {
                BindingLog
                    .binding_history(event.channel_id)
                    .is_ok_and(|history| current(&history) == Some(event))
            })
    }
}

#[cfg(unix)]
fn delivery_status(
    root: &Path,
    channel: u64,
    pieces: &[PieceWork],
    draining: bool,
    deadline: Instant,
) -> Body {
    if pieces.is_empty() {
        return Body::Notice;
    }
    let keys = pieces.iter().map(|p| (p.unit_key.clone(), p.index));
    let keys: Vec<_> = keys.collect();
    let posted =
        delivery_evidence::local_batches(root, channel, &keys, deadline, |range, ledger| {
            pieces[range].iter().all(|piece| {
                ledger
                    .latest_piece(&piece.unit_key, piece.index)
                    .is_some_and(|(_, record)| {
                        record.matches_posted_payload(
                            &piece.payload,
                            matches!(piece.reply, Some(ReplyRef::Thinking(_, true))),
                        )
                    })
            })
        });
    match posted {
        None => Body::Pending,
        Some(_) if draining => Body::Drained,
        Some(_) => Body::Notice,
    }
}

#[cfg(unix)]
pub(super) fn read(
    root: &Path,
    channel: u64,
    logical: Option<&str>,
    (shadow, nonce): (ShadowProvider, &str),
    (path, offset): (&Path, u64),
    stamp: Fingerprint,
    (end_id, assistant_only_from): (String, Option<u64>),
) -> Option<Proof> {
    let mut delivery = Box::new(Delivery {
        stamp,
        binding: None,
        body: Body::Notice,
        candidate: None,
    });
    if let Some(logical) = logical {
        let history = BindingLog.binding_history(channel).ok()?;
        let event = current(&history)?;
        if event.channel_id != channel
            || event.provider != shadow
            || event.tmux_session != logical
            || event.execution_nonce != nonce
        {
            return None;
        }
        let source = bound_source(event)?;
        if source.path != path || source.ino != delivery.stamp.ino {
            return None;
        }
        let binding = SourceBinding {
            channel_id: channel,
            provider: shadow,
            source: source.clone(),
        };
        let mut ends = durable_for_binding(root, &history, &binding, event.seq).ok()?;
        let draining = if let Some(end) = ends.iter().find(|end| end.cutoff > offset) {
            if end.cutoff != delivery.stamp.len
                || end.binding_seq != event.seq
                || end.open_after <= offset
            {
                return None;
            }
            if assistant_only_from.is_some() && end.end_id != end_id {
                return Some(Proof::Mixed);
            }
            end.end_id == end_id
        } else {
            let mut facts = InputFacts::open(binding).ok()?;
            facts.set_restart_ends(ends.clone());
            delivery.candidate = facts
                .prepare_physical_end(end_id, event, &delivery.stamp, assistant_only_from)
                .ok()?;
            if assistant_only_from.is_some() && delivery.candidate.is_none() {
                return Some(Proof::Mixed);
            }
            if let Some(candidate) = &delivery.candidate {
                if candidate.end().open_after <= offset {
                    return None;
                }
                ends.push(
                    candidate
                        .verified(ends.last().map_or(0, |end| end.cutoff))
                        .ok()?,
                );
            }
            false
        };
        let deadline = Instant::now() + OWED_READ_LIMIT;
        let (cursor, version) = delivery_evidence::source_for_live_end(
            root,
            channel,
            path,
            (delivery.stamp.dev, delivery.stamp.ino),
            (offset, delivery.stamp.len),
            deadline,
        )?;
        if !same_file(&cursor.source, source) {
            return None;
        }
        let pieces = replay_ended_body(
            event,
            &history,
            &cursor,
            (offset, &delivery.stamp),
            version,
            ends,
            deadline,
        )?;
        delivery.body = delivery_status(root, channel, &pieces, draining, deadline);
        delivery.binding = Some(event.clone());
    }
    delivery
        .is_current(path)
        .then_some(Proof::Delivery(delivery))
}
