//! The reply anchor recorded for a prepared serial, read back by retries of the same piece.

use serde::{Deserialize, Deserializer};

use super::LedgerState;

/// A present `reply_to`, `null` included, so an absent field stays `None`.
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

    /// Whether a prepared serial replied to `anchor`; a standalone `ReplyTo` still before its
    /// `Prepared` names no reply yet.
    pub(crate) fn replied(&self, anchor: u64) -> bool {
        self.reply_tos
            .range(..self.next_serial)
            .any(|(_, old)| *old == anchor)
    }

    /// A `Prepared` carrying its reply settles the serial's reply over any standalone `ReplyTo`.
    pub(super) fn settle_reply(&mut self, serial: u64, reply: Option<Option<u64>>) {
        match reply {
            Some(Some(anchor)) => self.reply_tos.insert(serial, anchor),
            Some(None) => self.reply_tos.remove(&serial),
            None => None,
        };
    }

    /// As an output origin: only for the next serial, before its `Prepared`, never replaced.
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
