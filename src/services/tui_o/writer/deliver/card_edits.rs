use super::super::translate::{self, Thoughts};
use super::*;
use crate::services::tui_o::store::ledger::{
    PostConfirmation,
    exclusion_reason::{OUTPUT_EXPIRED, STALE_BACKLOG},
    tool_cards::CardEntry,
};

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink> ChannelWriter<P, L, A> {
    pub(in crate::services::tui_o::writer) async fn edit_card(
        &mut self,
        key: &crate::services::tui_o::shadow::UnitKey,
        edit: &super::super::tool_cards::edits::Edit,
    ) -> bool {
        let ledger = self.store.ledger();
        let post_abandoned = ledger.latest_piece(key, 0).is_some_and(|(serial, piece)| {
            let unposted = matches!(
                piece.outcome,
                Some(
                    PieceOutcome::Unresolved(_)
                        | PieceOutcome::Ambiguous(_)
                        | PieceOutcome::NotFound
                        | PieceOutcome::NotSent
                )
            );
            unposted && !ledger.awaits_send(serial)
        });
        if post_abandoned || matches!(ledger.excluded(key), Some(STALE_BACKLOG | OUTPUT_EXPIRED)) {
            return true;
        }
        let Some(target) = ledger.tool_card_message(key) else {
            return false;
        };
        if !self.edit_posted(target, edit.contents(), None).await {
            return false;
        }
        if self.store.ledger().tool_card_released(key) {
            return true;
        }
        let entry = CardEntry::Edited {
            key: key.clone(),
            statuses: edit.statuses(),
        };
        self.record(entry.into()).is_ok()
    }

    pub(in crate::services::tui_o::writer) async fn edit_posted(
        &mut self,
        (serial, id): (u64, u64),
        (content, original): (String, String),
        epoch: Option<u64>,
    ) -> bool {
        if self.is_stopped() || self.stopping() {
            return false;
        }
        let Some(_held) = self.lease.try_acquire(self.channel, serial) else {
            return false;
        };
        if let Some(epoch) = epoch {
            if !confirm::same_post(self.port.as_ref(), self.channel, id, &original).await
                || self.stopping()
            {
                return false;
            }
            let ledger = self.store.ledger();
            let Some(p) = ledger.piece(serial) else {
                return false;
            };
            if self.gate.current().epoch() != Some(epoch)
                || p.outcome != Some(PieceOutcome::Posted(id))
                || ledger.excluded(&p.unit_key).is_some()
            {
                return false;
            }
            let seen = PostConfirmation::readback(serial, p, id, self.port.bot_id(), &original);
            if self
                .record(LedgerEntry::ThoughtTranslation {
                    seen: Box::new(seen),
                    payload: content.clone(),
                })
                .is_err()
            {
                return false;
            }
        }
        let origin = self.store.ledger().output_origin(serial).cloned();
        let request = self
            .port
            .edit_tool_card(self.channel, id, content.clone(), original, origin);
        tokio::pin!(request);
        let start = poll_fn(|cx| {
            let admitted = |owner| {
                epoch
                    .is_none_or(|e| e == owner)
                    .then(|| request.as_mut().poll(cx))
            };
            Poll::Ready(self.gate.admit(admitted).flatten())
        })
        .await;
        let outcome = match start {
            Some(Poll::Ready(outcome)) => outcome,
            Some(Poll::Pending) => match tokio::time::timeout(POST_TIMEOUT, request).await {
                Ok(outcome) => outcome,
                Err(error) => PostOutcome::Uncertain(error.to_string()),
            },
            None => return false,
        };
        let kind = if epoch.is_none() { "tool" } else { "thought" };
        let channel = self.channel;
        match outcome {
            PostOutcome::Created(message)
                if message.id == id
                    && message.author_id == self.port.bot_id()
                    && message.content == content =>
            {
                tracing::info!(channel, msg_id = id, "[tui_o] {kind} card edited");
            }
            PostOutcome::Refused(status) => {
                tracing::info!(
                    channel,
                    msg_id = id,
                    status,
                    "[tui_o] {kind} card edit refused"
                );
            }
            _ => {
                tracing::warn!(channel, msg_id = id, "[tui_o] {kind} card edit pending");
                return false;
            }
        }
        true
    }

    pub(in super::super) async fn advance_thoughts(&mut self, thoughts: &mut Thoughts) {
        if thoughts.pending.is_empty()
            && thoughts.edits.as_ref().is_none_or(|(_, rx)| rx.is_empty())
        {
            return;
        }
        let channel = self.channel();
        thoughts.pending.retain_mut(|(key, index, source)| {
            let ledger = self.store().ledger();
            if ledger.excluded(key).is_some() {
                return false;
            }
            let Some((serial, p)) = ledger.latest_piece(key, *index) else {
                return true;
            };
            let Some(PieceOutcome::Posted(id)) = p.outcome else {
                return true;
            };
            let Some(epoch) = self.gate.current().epoch() else {
                return true;
            };
            let Some(endpoint) = translate::configured_endpoint(
                crate::config_live_reload::thinking_translate_endpoint(),
            ) else {
                return false;
            };
            let tx = thoughts
                .edits
                .get_or_insert_with(tokio::sync::mpsc::unbounded_channel)
                .0
                .clone();
            let port = self.port.clone();
            let original = std::mem::take(source);
            let provider = if key.provider == ShadowProvider::Claude {
                "claude"
            } else {
                "codex"
            };
            tokio::spawn(async move {
                let translate = async {
                    if !confirm::same_post(port.as_ref(), channel, id, &original).await {
                        return None;
                    }
                    translate::translate_thought(provider, endpoint, &original).await
                };
                if let Some(translated) =
                    tokio::select! { _ = tx.closed() => None, result = translate => result }
                    && tx
                        .send(((serial, id), (translated, original), epoch))
                        .is_ok()
                {
                    crate::services::tui_o::store::wake::wake(channel);
                }
            });
            false
        });
        if let Some((_, rx)) = &mut thoughts.edits {
            while let Ok((target, contents, epoch)) = rx.try_recv() {
                self.edit_posted(target, contents, Some(epoch)).await;
            }
        }
    }
}
