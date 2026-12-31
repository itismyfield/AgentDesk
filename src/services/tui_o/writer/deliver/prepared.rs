use super::*;
pub(super) use crate::services::cluster::intake_router_hook::owner_record::output::Artifact;
use crate::services::tui_o::shadow::UnitKind;
use crate::services::tui_o::store::ledger::PostConfirmation;
use crate::services::tui_o::store::ledger::exclusion_reason::IMAGE_ATTEMPTED;
use crate::services::tui_o::writer::reply_anchor::{Anchors, Reply, ReplyRef};

pub(super) fn append_origins(
    store: &mut ChannelStore,
    serial: u64,
    origin: Option<Artifact>,
    reply_to: Option<u64>,
) -> Result<(), String> {
    if let Some(artifact) = origin {
        store
            .append_ledger(LedgerEntry::OutputOrigin { serial, artifact })
            .map_err(|e| format!("output origin: {e:?}"))?;
    }
    if let Some(anchor) = reply_to.filter(|_| store.ledger().reply_to(serial).is_none()) {
        store
            .append_ledger(LedgerEntry::ReplyTo { serial, anchor })
            .map_err(|e| format!("reply anchor: {e:?}"))?;
    }
    Ok(())
}

pub(super) fn image_attempt(piece: &PieceWork) -> LedgerEntry {
    LedgerEntry::Excluded {
        unit_key: piece.unit_key.clone(),
        reason: IMAGE_ATTEMPTED.into(),
        settled_coord: None,
    }
}

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink> ChannelWriter<P, L, A> {
    pub(super) async fn deliver_image(
        &mut self,
        piece: &PieceWork,
        attachment: &ImageAttachment,
        settled_coord: Option<SettledCoord>,
    ) -> Step {
        let ledger = self.store.ledger();
        let unsent = ledger.unsent_original(&piece.unit_key, piece.index);
        if ledger.settled_exclusion(&piece.unit_key, piece.index) {
            return Step::Done;
        }
        if unsent.is_some_and(resend_waits) {
            return Step::LeaseBusy;
        }
        if unsent.is_none() && ledger.image_attempted(&attachment.sha256) {
            return self
                .record(image_attempt(piece))
                .map_or_else(|step| step, |()| Step::Done);
        }
        self.send_prepared(piece, None, None, Some(attachment), settled_coord)
            .await
    }

    pub(super) fn close_open_image(&mut self) -> Result<(), Step> {
        let ledger = self.store.ledger();
        if self.is_stopped() || ledger.violation().is_some() {
            return Ok(());
        }
        if let Some((serial, piece)) = ledger.unresolved()
            && piece.unit_key.kind == UnitKind::ToolImage
        {
            self.record(LedgerEntry::Unresolved {
                serial,
                reason: "image attempt open at boot; not re-posted".into(),
            })?;
        }
        Ok(())
    }

    pub(super) async fn record_image_outcome(
        &mut self,
        serial: u64,
        outcome: PostOutcome,
        settled_coord: Option<SettledCoord>,
    ) -> Step {
        let bot_id = self.port.bot_id();
        let reason = match outcome {
            PostOutcome::Created(message) if message.author_id == bot_id => {
                let confirmation = self
                    .store
                    .ledger()
                    .piece(serial)
                    .filter(|piece| message.id != 0 && piece.payload == message.content)
                    .map(|piece| {
                        Box::new(PostConfirmation::new(serial, piece, message.id, bot_id))
                    });
                let entry = LedgerEntry::Posted {
                    tool_card_members: Vec::new(),
                    serial,
                    msg_id: message.id,
                    confirmation,
                    settled_coord,
                };
                return self
                    .record_post(entry)
                    .await
                    .map_or_else(|step| step, |()| Step::Done);
            }
            PostOutcome::Created(_) => "image_unconfirmed: different author".into(),
            PostOutcome::Refused(status) => format!("image_refused:{status}"),
            PostOutcome::Uncertain(detail) => format!("image_unconfirmed: {detail}"),
            PostOutcome::Withheld(reason) => reason,
            PostOutcome::NotSent(reason, retry_at) => {
                return self.record_not_sent(serial, &reason, retry_at);
            }
        };
        tracing::warn!(channel = self.channel, serial, %reason, "[tui_o] image upload unconfirmed");
        self.record(LedgerEntry::Unresolved { serial, reason })
            .map_or_else(|step| step, |()| Step::Done)
    }

    fn record_not_sent(
        &mut self,
        serial: u64,
        reason: &str,
        retry_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Step {
        tracing::warn!(
            channel = self.channel,
            serial,
            reason,
            "[tui_o] piece not sent; it stays owed"
        );
        if let Err(step) = self.record(LedgerEntry::NotSent { serial, retry_at }) {
            return step;
        }
        let local = self.store.ledger().piece(serial);
        if local.is_some_and(|piece| piece.local_retry.is_some()) {
            Step::Done
        } else {
            Step::LeaseBusy
        }
    }

    pub(crate) fn attach_reply_anchors(&mut self, anchors: Anchors) {
        match self.store.anchor_bindings() {
            Ok(bindings) => anchors.pinned(bindings),
            Err(error) => {
                tracing::warn!(channel = self.channel, %error, "[tui_o] anchor journal unread")
            }
        }
        self.reply_anchors = Some(anchors);
    }

    pub(super) async fn reply_for(&mut self, piece: &PieceWork) -> Result<Option<u64>, Step> {
        let ledger = self.store.ledger();
        if let Some((serial, _)) = ledger.unsent_original(&piece.unit_key, piece.index) {
            return Ok(ledger.reply_to(serial));
        }
        let (coord, can_reply) = match &piece.reply {
            Some(
                ReplyRef::At(coord)
                | ReplyRef::Progress(Some(coord))
                | ReplyRef::Answer(Some(coord), _),
            ) => (coord, true),
            Some(ReplyRef::Thinking(Some(coord), _)) => (coord, false),
            Some(ReplyRef::Fixed(anchor)) => return Ok(Some(*anchor)),
            _ => return Ok(None),
        };
        let can_reply = can_reply
            && matches!(piece.unit_key.kind, UnitKind::Body | UnitKind::ToolImage)
            && !piece.payload.trim().is_empty();
        let Some(anchors) = &self.reply_anchors else {
            return Ok(None);
        };
        let (binding, marks, inputs) = match anchors.resolve(coord) {
            Reply::Wait => {
                return Err(super::super::diagnostics::before_prepare(
                    piece,
                    "reply_anchor_wait",
                    Step::LeaseBusy,
                ));
            }
            Reply::Unbound { cause, turn } => {
                let unanchored = Some((coord.source.clone(), turn));
                if can_reply && self.unanchored != unanchored {
                    self.unanchored = unanchored;
                    tracing::info!(channel = self.channel, cause, range = ?coord.range,
                        "[tui_o] reply unanchored");
                }
                return Ok(None);
            }
            Reply::To {
                binding,
                record,
                marks,
                inputs,
            } => {
                if record {
                    self.store.record_anchor(&binding).map_err(|error| {
                        tracing::warn!(channel = self.channel, %error, "[tui_o] reply anchor held");
                        super::super::diagnostics::before_prepare(
                            piece,
                            "reply_anchor_write",
                            Step::LeaseBusy,
                        )
                    })?;
                    anchors.pinned([binding.clone()]);
                }
                (binding, marks, inputs)
            }
        };
        for message in marks {
            self.port.mark_joined(self.channel, message).await;
        }
        if !can_reply {
            return Ok(None);
        }
        if piece.unit_key.kind == UnitKind::ToolImage {
            return Ok(inputs.last().copied());
        }
        let ledger = self.store.ledger();
        let Some(anchor) = inputs.into_iter().find(|anchor| !ledger.replied(*anchor)) else {
            return Ok(None);
        };
        tracing::info!(channel = self.channel, run_start = binding.run_start,
            anchor, range = ?coord.range, "[tui_o] reply anchored");
        Ok(Some(anchor))
    }

    pub(super) fn executed(&self, output: Option<&Artifact>) -> bool {
        let scope = self.port.output_scope();
        let executed = scope.is_none_or(|scope| scope.executed(output));
        if !executed {
            let channel = self.channel;
            tracing::warn!(channel, ?output, "[tui_o] other execution's output closed");
        }
        executed
    }

    pub(super) fn piece_origins(
        &self,
        key: &PieceKey,
    ) -> (Option<Artifact>, Option<u64>, Option<super::PreparedNotice>) {
        let ledger = self.store.ledger();
        let Some((serial, piece)) = ledger.latest_piece(key.unit(), key.piece_index()) else {
            return (None, None, None);
        };
        (
            ledger.output_origin(serial).cloned(),
            ledger.reply_to(serial),
            piece.summary,
        )
    }
    pub(super) async fn record_outcome(
        &mut self,
        serial: u64,
        payload: &str,
        outcome: PostOutcome,
        settled_coord: Option<SettledCoord>,
    ) -> Step {
        let entry = match outcome {
            PostOutcome::Created(message) if message.author_id == self.port.bot_id() => {
                let content_matches = message.content.trim() == payload.trim();
                if !content_matches {
                    self.alarms
                        .raise(self.channel, WriterAlarm::ContentTransform { serial });
                }
                let piece = self.store.ledger().piece(serial);
                LedgerEntry::Posted {
                    serial,
                    msg_id: message.id,
                    tool_card_members: piece
                        .map(|piece| piece.tool_card_members.clone())
                        .unwrap_or_default(),
                    confirmation: piece
                        .filter(|piece| {
                            message.id != 0 && content_matches && piece.payload == payload
                        })
                        .map(|piece| {
                            Box::new(PostConfirmation::new(
                                serial,
                                piece,
                                message.id,
                                self.port.bot_id(),
                            ))
                        }),
                    settled_coord,
                }
            }
            PostOutcome::NotSent(reason, retry_at) => {
                return self.record_not_sent(serial, &reason, retry_at);
            }
            PostOutcome::Withheld(reason) => {
                if let Err(step) = self.record(LedgerEntry::Unresolved {
                    serial,
                    reason: reason.clone(),
                }) {
                    return step;
                }
                return self.stop(WriterAlarm::Unresolved {
                    serial,
                    reason,
                    stalls_output: true,
                });
            }
            PostOutcome::Refused(status) => {
                if let Err(step) = self.record(LedgerEntry::Rejected { serial, status }) {
                    return step;
                }
                let ledger = self.store.ledger();
                let piece = ledger.piece(serial);
                let display = piece.is_some_and(|p| ledger.is_display(&p.unit_key));
                let reason = if display {
                    "display skipped"
                } else if matches!(
                    piece.and_then(|p| p.local_retry.as_ref()),
                    Some(LocalRetryMark::Attempt { .. })
                ) {
                    "local retry budget exhausted"
                } else {
                    "blocked serial; fix the refusal and use /clear for a fresh session"
                };
                tracing::warn!(
                    channel = self.channel,
                    serial,
                    status,
                    "[tui_o] POST rejected; {reason}"
                );
                if display {
                    return Step::Done;
                }
                return self.stop(WriterAlarm::Blocked { serial, status });
            }
            PostOutcome::Created(_) | PostOutcome::Uncertain(_) => {
                return self
                    .settle_open_at(settled_coord.map(|coord| (serial, coord)), false)
                    .await
                    .map_or_else(|step| step, |()| Step::Done);
            }
        };
        self.record_post(entry)
            .await
            .map_or_else(|step| step, |()| Step::Done)
    }
}
