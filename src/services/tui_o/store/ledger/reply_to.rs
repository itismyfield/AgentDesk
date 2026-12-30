use serde::{Deserialize, Deserializer};

use super::LedgerState;
use crate::services::tui_o::shadow::UnitKind;

pub(super) fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<u64>>, D::Error> {
    Option::<u64>::deserialize(d).map(Some)
}

impl LedgerState {
    #[cfg(any(test, feature = "test-support"))]
    pub fn reply_to_for_test(&self, serial: u64) -> Option<u64> {
        self.reply_to(serial)
    }

    pub(crate) fn reply_to(&self, serial: u64) -> Option<u64> {
        self.reply_tos.get(&serial).copied()
    }

    pub(crate) fn replied(&self, anchor: u64) -> bool {
        self.reply_tos
            .range(..self.next_serial)
            .any(|(serial, old)| {
                *old == anchor
                    && self
                        .pieces
                        .get(serial)
                        .is_none_or(|piece| piece.unit_key.kind != UnitKind::ToolImage)
            })
    }

    pub(super) fn settle_reply(&mut self, serial: u64, reply: Option<Option<u64>>) {
        match reply {
            Some(Some(anchor)) => self.reply_tos.insert(serial, anchor),
            Some(None) => self.reply_tos.remove(&serial),
            None => None,
        };
    }

    pub(super) fn replay_reply_to(&mut self, serial: u64, anchor: u64) {
        let replaced = self
            .reply_tos
            .get(&serial)
            .is_some_and(|old| *old != anchor);
        if serial != self.next_serial || self.open_serial.is_some() || replaced {
            self.violate("reply anchor must precede its own prepared serial".into());
        } else {
            self.reply_tos.insert(serial, anchor);
        }
    }
}
