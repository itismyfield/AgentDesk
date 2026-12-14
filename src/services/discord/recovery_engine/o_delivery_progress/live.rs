use crate::services::claude::herdr_turn::{EndedTurn, ended_turn};
use crate::services::codex_tui::rollout_tail::RolloutRecordDecoder;
use crate::services::provider::cancel_token_claude_interrupt::HerdrTurnStart;
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::tui_o::shadow::{
    IDENTITY_VERSION, ShadowProvider, SourceBinding,
    capture::{Fingerprint, same_file},
    identity::THINKING_LABEL,
};
use crate::services::tui_o::store::{delivery_evidence, ledger::PieceOutcome, restart_end};
use crate::services::tui_o::writer::{
    binding::{BindingEvent, BindingEvents, BindingLog, BindingRecord, BindingTarget},
    input_facts::{InputFacts, PreparedPhysicalEnd},
    physical_body::physical_body_pieces,
    pieces::PieceWork,
    reply_anchor::ReplyRef,
    restart_end::validated_durable,
};
use std::{fs::File, path::Path, sync::Arc};
use tokio::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord::recovery_engine) enum Body {
    Empty,
    Posted,
    Pending,
}

pub(in crate::services::discord::recovery_engine) enum Proof {
    Terminal,
    Mixed,
    Delivery(Box<Delivery>),
}

pub(in crate::services::discord::recovery_engine) struct Delivery {
    stamp: Fingerprint,
    binding: Option<BindingEvent>,
    pub body: Body,
    pub candidate: Option<PreparedPhysicalEnd>,
}

fn current(history: &[BindingEvent]) -> Option<&BindingEvent> {
    history
        .iter()
        .rev()
        .find(|event| !matches!(event.record, BindingRecord::Rejected { .. }))
}

impl Delivery {
    pub fn is_current(&self, path: &Path) -> bool {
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

fn delivery_status(root: &Path, channel: u64, pieces: &[PieceWork], deadline: Instant) -> Body {
    if pieces.is_empty() {
        return Body::Empty;
    }
    let requested: Vec<_> = pieces
        .iter()
        .map(|p| (p.unit_key.clone(), p.index))
        .collect();
    let posted =
        delivery_evidence::local_batches(root, channel, &requested, deadline, |range, ledger| {
            pieces[range].iter().all(|piece| {
                ledger
                    .latest_piece(&piece.unit_key, piece.index)
                    .is_some_and(|(_, record)| {
                        matches!(record.outcome, Some(PieceOutcome::Posted(id)) if id != 0)
                            && (record.payload == piece.payload
                                || (matches!(piece.reply, Some(ReplyRef::Thinking(_, true)))
                                    && piece.payload.strip_prefix(THINKING_LABEL)
                                        == Some(record.payload.as_str())))
                    })
            })
        });
    if posted.is_some() {
        Body::Posted
    } else {
        Body::Pending
    }
}

pub(in crate::services::discord::recovery_engine) fn read(
    root: &Path,
    provider: &ProviderKind,
    channel: u64,
    logical: Option<&str>,
    start: &HerdrTurnStart,
    actor: &Arc<CancelToken>,
    end_id: String,
) -> Option<Proof> {
    let mut file = File::open(&start.source).ok()?;
    let stamp = Fingerprint::of(&file.metadata().ok()?).ok()?;
    if start.file != Some((stamp.dev, stamp.ino)) || stamp.len < start.offset {
        return None;
    }
    let (shadow, native) = match provider {
        ProviderKind::Claude => (
            ShadowProvider::Claude,
            ended_turn(&mut file, start.submitted_at?, stamp.len).ok()?,
        ),
        ProviderKind::Codex => (
            ShadowProvider::Codex,
            RolloutRecordDecoder::replay_ended_herdr_turn(
                &mut file,
                start.offset,
                stamp.len,
                actor,
            )?,
        ),
        _ => return None,
    };
    if Fingerprint::of(&file.metadata().ok()?).ok()? != stamp {
        return None;
    }
    match native {
        EndedTurn::Terminal => return Some(Proof::Terminal),
        EndedTurn::Mixed => return Some(Proof::Mixed),
        EndedTurn::NoTerminal => {}
    }
    let mut delivery = Box::new(Delivery {
        stamp,
        binding: None,
        body: Body::Empty,
        candidate: None,
    });
    if let Some(logical) = logical {
        let history = BindingLog.binding_history(channel).ok()?;
        let event = current(&history)?;
        if event.channel_id != channel
            || event.provider != shadow
            || event.tmux_session != logical
            || event.execution_nonce != start.execution_nonce
        {
            return None;
        }
        let source = match &event.record {
            BindingRecord::Bound {
                new: BindingTarget::Source(source),
                ..
            }
            | BindingRecord::Resolved { source, .. } => source,
            _ => return None,
        };
        if source.path != start.source || source.ino != delivery.stamp.ino {
            return None;
        }
        let binding = SourceBinding {
            channel_id: channel,
            provider: shadow,
            source: source.clone(),
        };
        let mut records = restart_end::read_durable(root, channel).ok()?;
        records.retain(|end| end.provider == shadow && same_file(&end.source, source));
        let count = records.len();
        let mut ends = validated_durable(records, &history, &binding).ok()?;
        if ends.len() != count || ends.iter().any(|end| end.binding_seq > event.seq) {
            return None;
        }
        if let Some(end) = ends.iter().find(|end| end.cutoff > start.offset) {
            if end.cutoff != delivery.stamp.len
                || end.binding_seq != event.seq
                || end.open_after <= start.offset
            {
                return None;
            }
        } else {
            let mut facts = InputFacts::open(binding).ok()?;
            facts.set_restart_ends(ends.clone());
            delivery.candidate = facts
                .prepare_physical_end(end_id, event, &delivery.stamp)
                .ok()?;
            if let Some(candidate) = &delivery.candidate {
                if candidate.end().open_after <= start.offset {
                    return None;
                }
                ends.push(
                    candidate
                        .verified(ends.last().map_or(0, |end| end.cutoff))
                        .ok()?,
                );
            }
        }
        let deadline = Instant::now() + super::OWED_READ_LIMIT;
        let (cursor, version) = delivery_evidence::source_for_turn(
            root,
            channel,
            &start.source,
            start.file?,
            (start.offset, delivery.stamp.len),
            Some(IDENTITY_VERSION),
            deadline,
        )?;
        if !same_file(&cursor.source, source) {
            return None;
        }
        let pieces = physical_body_pieces(
            event,
            &cursor,
            start.offset,
            &delivery.stamp,
            version,
            ends,
            deadline,
        )?;
        delivery.body = delivery_status(root, channel, &pieces, deadline);
        delivery.binding = Some(event.clone());
    }
    delivery
        .is_current(&start.source)
        .then_some(Proof::Delivery(delivery))
}
