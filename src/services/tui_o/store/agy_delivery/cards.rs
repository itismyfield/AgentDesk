use super::{Attempt, Card, SPEECH_PIECE, Stage, State};

impl Card {
    pub fn speech(&self) -> bool {
        self.piece >= SPEECH_PIECE
    }

    pub fn omitted(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|w| matches!(w.attempt, Attempt::Omitted(_)))
    }
}

impl State {
    pub fn answer_receipt(&self) -> Option<&super::Receipt> {
        self.receipts.last().or_else(|| {
            let cards = &self.live.as_ref()?.cards;
            cards.iter().rev().find(|c| c.speech())?.receipt.as_ref()
        })
    }

    pub fn display(&self, index: Option<usize>) -> bool {
        index
            .and_then(|i| self.live.as_ref()?.cards.get(i))
            .is_some_and(|card| !card.speech())
    }

    pub fn cards_settled(&self) -> bool {
        self.live.as_ref().is_none_or(|live| {
            live.cards.iter().all(|card| {
                if card.speech() {
                    card.receipt.is_some() && card.pending.is_none()
                } else {
                    card.pending.is_none() || card.omitted()
                }
            })
        })
    }

    pub(super) fn valid_live(&self) -> bool {
        if !self.valid_attempt() {
            return false;
        }
        let Some(live) = &self.live else {
            return self.ended != Some(Stage::Cleared);
        };
        let mut positions = std::collections::HashSet::new();
        let mut messages = std::collections::HashSet::new();
        let mut bot = None;
        let last_speech = live.cards.iter().rposition(Card::speech);
        matches!(self.version, 4..=13)
            && (live.screen_decision.is_some() == (self.version == 13))
            && (live.screen_inputs.is_empty() || self.version >= 11)
            && (self.ended != Some(Stage::Cleared)
                || (self.version >= 5
                    && self.attempt.is_none()
                    && live.cards.iter().all(|card| {
                        card.receipt.is_some() && card.desired.is_none() && card.pending.is_none()
                    })))
            && !live.execution_nonce.is_nil()
            && live.cards.len() <= 4096
            && live.cards.iter().enumerate().all(|(index, card)| {
                positions.insert((card.ordinal, card.piece))
                    && (!card.speech() || card.image.is_none())
                    && card.translated_payload.as_ref().is_none_or(|text| {
                        !text.trim().is_empty()
                            && text.encode_utf16().count()
                                <= crate::domain::message_split::DISCORD_MSG_LIMIT
                    })
                    && card
                        .desired
                        .as_ref()
                        .is_none_or(|payload| !payload.is_empty() && card.pending.is_some())
                    && match (&card.receipt, &card.pending, card.payload.is_empty()) {
                        (None, Some(write), true) => {
                            !write.payload.is_empty()
                                && match write.attempt {
                                    Attempt::Prepared | Attempt::HandedOffWithHistory { .. } => {
                                        true
                                    }
                                    Attempt::Omitted(witness) => {
                                        self.version >= 12
                                            && !card.speech()
                                            && card.image.is_none()
                                            && (self.sealed()
                                                || last_speech.is_some_and(|last| last > index))
                                            && witness
                                                .is_none_or(|(_, id)| *bot.get_or_insert(id) == id)
                                    }
                                    Attempt::HandedOff => false,
                                }
                        }
                        (Some(receipt), pending, false) => {
                            *bot.get_or_insert(receipt.bot) == receipt.bot
                                && messages.insert(receipt.message)
                                && pending.as_ref().is_none_or(|write| {
                                    matches!(write.attempt, Attempt::Prepared | Attempt::HandedOff)
                                        && !write.payload.is_empty()
                                        && write.payload != card.payload
                                })
                        }
                        (None, None, true) => card
                            .image
                            .as_ref()
                            .is_some_and(|image| image.data.is_empty()),
                        _ => false,
                    }
            })
    }
}
