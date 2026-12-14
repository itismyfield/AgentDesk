use crate::services::claude::herdr_turn::{EndedTurn, TurnRead, ended_turn_read};
use crate::services::codex_tui::rollout_tail::RolloutRecordDecoder;
use crate::services::provider::cancel_token_claude_interrupt::HerdrTurnStart;
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::tui_o::shadow::{
    IDENTITY_VERSION, ShadowProvider, SourceBinding,
    capture::{Fingerprint, same_file},
};
use crate::services::tui_o::store::delivery_evidence;
use crate::services::tui_o::writer::{
    binding::{BindingEvent, BindingEvents, BindingLog, BindingRecord, bound_source},
    input_facts::{InputFacts, PreparedPhysicalEnd},
    pieces::PieceWork,
    reply_anchor::ReplyRef,
    restart_end::durable_for_binding,
    rotation::replay_ended_body,
};
use std::{fs::File, path::Path, sync::Arc};
use tokio::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord::recovery_engine) enum Body {
    Notice,
    Drained,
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
                        record.matches_posted_payload(
                            &piece.payload,
                            matches!(piece.reply, Some(ReplyRef::Thinking(_, true))),
                        )
                    })
            })
        });
    match (posted.is_some(), draining) {
        (false, _) => Body::Pending,
        (true, true) => Body::Drained,
        (true, false) => Body::Notice,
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
            match ended_turn_read(&mut file, start.submitted_at?, stamp.len).ok()? {
                TurnRead::Terminal(_) => Err(Proof::Terminal),
                TurnRead::Mixed { after_prompt } if after_prompt || logical.is_none() => {
                    Err(Proof::Mixed)
                }
                TurnRead::Mixed { .. } => Ok(Some(start.offset)),
                TurnRead::NoTerminal => Ok(None),
            },
        ),
        ProviderKind::Codex => (
            ShadowProvider::Codex,
            match RolloutRecordDecoder::replay_ended_herdr_turn(
                &mut file,
                start.offset,
                stamp.len,
                actor,
            )? {
                EndedTurn::Terminal => Err(Proof::Terminal),
                EndedTurn::Mixed => Err(Proof::Mixed),
                EndedTurn::NoTerminal => Ok(None),
            },
        ),
        _ => return None,
    };
    if Fingerprint::of(&file.metadata().ok()?).ok()? != stamp {
        return None;
    }
    let assistant_only_from = match native {
        Ok(offset) => offset,
        Err(proof) => return Some(proof),
    };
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
            || event.execution_nonce != start.execution_nonce
        {
            return None;
        }
        let source = bound_source(event)?;
        if source.path != start.source || source.ino != delivery.stamp.ino {
            return None;
        }
        let binding = SourceBinding {
            channel_id: channel,
            provider: shadow,
            source: source.clone(),
        };
        let mut ends = durable_for_binding(root, &history, &binding, event.seq).ok()?;
        let draining = if let Some(end) = ends.iter().find(|end| end.cutoff > start.offset) {
            if end.cutoff != delivery.stamp.len
                || end.binding_seq != event.seq
                || end.open_after <= start.offset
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
                if candidate.end().open_after <= start.offset {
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
        let pieces = replay_ended_body(
            event,
            &history,
            &cursor,
            (start.offset, &delivery.stamp),
            version,
            ends,
            deadline,
        )?;
        delivery.body = delivery_status(root, channel, &pieces, draining, deadline);
        delivery.binding = Some(event.clone());
    }
    delivery
        .is_current(&start.source)
        .then_some(Proof::Delivery(delivery))
}
