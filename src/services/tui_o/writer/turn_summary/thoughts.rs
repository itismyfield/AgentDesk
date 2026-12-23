use super::*;
use crate::services::tui_o::writer::{
    AlarmSink, DeliveryLease, DiscordPort, confirm, deliver::ChannelWriter, reply_anchor::ReplyRef,
    translate,
};
use crate::services::tui_o::{
    shadow::THINKING_LABEL,
    store::{ledger::PieceOutcome, wake},
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

type Edit = (u64, u64, String, String, u64);

#[derive(Default)]
pub(super) struct Thoughts {
    pending: Vec<(UnitKey, u32, String)>,
    edits: Option<(UnboundedSender<Edit>, UnboundedReceiver<Edit>)>,
}

impl TurnSummaryRun {
    pub(in super::super) fn observe_thoughts(&mut self, row: &Value, out: &[Derived]) {
        let Some(turn) = &mut self.open else {
            return;
        };
        if turn.source != self.current_source || !turn.eligible {
            return;
        }
        let codex_label = self.provider == ShadowProvider::Codex
            && row["type"] == "response_item" && row["payload"]["role"] == "assistant"
            && row["payload"]["phase"] == "commentary"
            && out.iter().any(|x| matches!(x, Derived::Piece(p) if p.index == 0 && p.payload.starts_with(THINKING_LABEL)));
        for item in out {
            if let Derived::Piece(p) = item
                && p.unit_key.kind == UnitKind::Body
                && (codex_label || matches!(p.reply, Some(ReplyRef::Thinking(..))))
                && translate::configured_endpoint().is_some()
                && translate::needs_translation(&p.payload)
            {
                turn.thoughts
                    .pending
                    .push((p.unit_key.clone(), p.index, p.payload.clone()));
            }
        }
    }

    pub(in super::super) async fn translate_thoughts<
        P: DiscordPort,
        L: DeliveryLease,
        A: AlarmSink,
    >(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
    ) {
        for turn in self.open.iter_mut().chain(self.parked.values_mut()) {
            turn.thoughts.advance(writer).await;
        }
    }
}

impl Thoughts {
    async fn advance<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
    ) {
        if self.pending.is_empty() && self.edits.as_ref().is_none_or(|(_, rx)| rx.is_empty())
            || !writer.delivery_allowed(true)
        {
            return;
        }
        let channel = writer.channel();
        self.pending.retain_mut(|(key, index, source)| {
            let ledger = writer.store().ledger();
            if ledger.excluded(key).is_some() {
                return false;
            }
            let Some((serial, p)) = ledger.latest_piece(key, *index) else {
                return true;
            };
            let Some(PieceOutcome::Posted(id)) = p.outcome else {
                return true;
            };
            let Some(epoch) = writer.gate.current().epoch() else {
                return true;
            };
            let Some(endpoint) = translate::configured_endpoint() else {
                return false;
            };
            let tx = self.edits.get_or_insert_with(unbounded_channel).0.clone();
            let port = writer.port.clone();
            let original = std::mem::take(source);
            let provider = if key.provider == ShadowProvider::Claude {
                "claude"
            } else {
                "codex"
            };
            tokio::spawn(async move {
                let visible = || async {
                    confirm::bounded(port.message(channel, id))
                        .await
                        .ok()
                        .flatten()
                        .is_some_and(|m| {
                            m.id == id
                                && m.author_id == port.bot_id()
                                && confirm::echo_text(&m.content) == confirm::echo_text(&original)
                        })
                };
                let translate = async {
                    if !visible().await {
                        return None;
                    }
                    let translated =
                        translate::translate_thought(provider, endpoint, &original).await?;
                    visible().await.then_some(translated)
                };
                if let Some(translated) =
                    tokio::select! { _ = tx.closed() => None, result = translate => result }
                    && tx.send((serial, id, original, translated, epoch)).is_ok()
                {
                    wake::wake(channel);
                }
            });
            false
        });
        if let Some((_, rx)) = &mut self.edits {
            while let Ok((serial, id, original, text, epoch)) = rx.try_recv() {
                writer
                    .edit_posted((serial, id), (text, original), Some(epoch), None)
                    .await;
            }
        }
    }
}
