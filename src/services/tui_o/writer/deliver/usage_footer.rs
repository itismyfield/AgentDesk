use super::*;

use crate::services::runtime_store::usage_footer;
use crate::services::tui_o::shadow::UnitKind;
use crate::services::tui_o::store::ledger::PieceDetails;
use crate::services::turn_summary_line::quota::Quota;

async fn apply_preference(pool: Option<&sqlx::PgPool>, piece: &PieceWork) -> PieceWork {
    let mut piece = piece.clone();
    if piece.unit_key.is_turn_summary()
        && let Some(range) = Quota::line_range(&piece.payload)
        && !usage_footer::enabled(pool, piece.unit_key.channel_id).await
    {
        piece.payload.replace_range(range, "");
    }
    piece
}

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink> ChannelWriter<P, L, A> {
    pub(super) async fn deliver_piece(
        &mut self,
        piece: &PieceWork,
        settled_coord: Option<SettledCoord>,
    ) -> Step {
        let ledger = self.store.ledger();
        if ledger.excluded(&piece.unit_key).is_some() {
            return Step::Done;
        }
        let disposition = self
            .receipts
            .disposition(ledger, &piece.unit_key, piece.index);
        let (piece, approved) = match disposition {
            PieceDisposition::Blocked { serial, status } => {
                tracing::warn!(channel = self.channel, serial, status, unit_key = ?piece.unit_key,
                    "[tui_o] output blocked; fix the refusal and use /clear for a fresh session");
                return self.stop(WriterAlarm::Blocked { serial, status });
            }
            PieceDisposition::Settled => return Step::Done,
            PieceDisposition::Open { .. } => {
                return self.stop(WriterAlarm::LedgerViolation {
                    detail: "open piece after settling".into(),
                });
            }
            PieceDisposition::Fresh
                if piece.payload.is_empty()
                    && piece.unit_key.kind == UnitKind::Tool
                    && piece.unit_key.native_key.ends_with("#card") =>
            {
                return self
                    .record(LedgerEntry::Excluded {
                        unit_key: piece.unit_key.clone(),
                        reason: "tool_card_empty".into(),
                        settled_coord,
                    })
                    .map_or_else(|step| step, |()| Step::Done);
            }
            PieceDisposition::Fresh | PieceDisposition::Authorized { .. }
                if self
                    .stale_backlog
                    .as_ref()
                    .is_some_and(|boot| boot.is_stale(piece, settled_coord.as_ref())) =>
            {
                return self.record_stale(&piece.unit_key, settled_coord);
            }
            PieceDisposition::Fresh | PieceDisposition::Authorized { .. }
                if ledger
                    .unsent_original(&piece.unit_key, piece.index)
                    .is_some_and(super::resend_waits) =>
            {
                return Step::LeaseBusy;
            }
            PieceDisposition::Authorized { rejected_serial } => {
                let Some(original) = ledger.piece(rejected_serial) else {
                    return self.stop(WriterAlarm::LedgerViolation {
                        detail: "approved piece missing".into(),
                    });
                };
                if original.payload != piece.payload {
                    tracing::warn!(channel = self.channel, rejected_serial, unit_key = ?piece.unit_key,
                        "[tui_o] rederived payload differs; sending ledger payload");
                }
                (
                    PieceWork {
                        tool_card_members: original.tool_card_members.clone(),
                        unit_key: original.unit_key.clone(),
                        index: original.piece_index,
                        payload: original.payload.clone(),
                        summary: original.summary.map(|notice| notice.outcome()),
                        notice_origin: original.notice_origin.clone(),
                        reply: ledger
                            .reply_to(rejected_serial)
                            .map(super::super::reply_anchor::ReplyRef::Fixed),
                    },
                    Some(rejected_serial),
                )
            }
            PieceDisposition::Fresh => {
                let mut piece = apply_preference(self.port.usage_footer_pool(), piece).await;
                if let Some(super::super::reply_anchor::ReplyRef::Answer(_, answer)) = &piece.reply
                    && let Some(payload) = answer
                        .project(
                            piece.index,
                            self.port
                                .answer_display(self.channel, answer.turn, &answer.raw),
                        )
                        .await
                {
                    if payload.is_empty() {
                        return self
                            .record(LedgerEntry::Excluded {
                                unit_key: piece.unit_key,
                                reason: "answer_table_posted".into(),
                                settled_coord,
                            })
                            .map_or_else(|step| step, |()| Step::Done);
                    }
                    piece.payload = payload;
                }
                (piece, None)
            }
        };
        let (serial, anchor_id) = (ledger.next_serial(), ledger.anchor());
        let mut retry_owner = OriginalGate::SendLocal;
        if approved.is_none()
            && let Some(mut hook) = self.repost.take()
        {
            let record = PieceRecord {
                details: PieceDetails {
                    prepared_at: chrono::Utc::now(),
                    summary: piece.summary.map(super::PreparedNotice::Plain),
                    notice_origin: piece.notice_origin.clone(),
                    payload: piece.payload.clone(),
                    ..PieceDetails::default()
                }
                .into(),
                unit_key: piece.unit_key.clone(),
                piece_index: piece.index,
                posted_payload_nonblank: false,
                posted_payload_thinking: false,
                anchor_id,
                epoch: 0,
                outcome: None,
            };
            let gate = hook.original(serial, record).await;
            self.repost = Some(hook);
            retry_owner = gate;
            match gate {
                OriginalGate::SendLocal | OriginalGate::SendPgManaged => {}
                OriginalGate::Admitted => return Step::Done,
                OriginalGate::Unknown => {
                    return super::super::diagnostics::before_prepare(
                        &piece,
                        "original_repost_route",
                        Step::LeaseBusy,
                    );
                }
            }
        }
        let local_retry = (approved.is_none() && retry_owner == OriginalGate::SendLocal)
            .then_some(LocalRetryMark::Budget);
        self.send_piece(&piece, local_retry, approved, settled_coord)
            .await
    }
}
