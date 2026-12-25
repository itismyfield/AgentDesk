//! Where a registration's rows may lie in its transcript.
use super::*;

pub(super) fn absorbed_hashes(value: &Value) -> Option<Vec<String>> {
    if value["type"] != "queue-operation"
        || value["operation"] != "remove"
        || value["reason"] != "absorbed_mid_turn"
        || value["isMeta"] == true
        || value["isSidechain"] == true
    {
        return None;
    }
    Some(receipt::exact_hashes(&exact_body(&value["content"])?))
}

pub(super) fn accepts_row(registration: &Registration, value: &Fact) -> bool {
    registration.receipts.is_empty()
        || value
            .row
            .as_deref()
            .is_some_and(|uuid| registration.receipts.iter().any(|known| known == uuid))
}

pub(super) struct Window {
    start: u64,
}

impl Window {
    pub(super) fn new(registration: &Registration) -> Self {
        let source = registration.ticket.source.as_ref();
        Self {
            start: source.map_or(u64::MAX, |s| s.offset),
        }
    }

    pub(super) fn contains(&self, offset: u64) -> bool {
        self.start <= offset
    }

    /// `enqueues` indexes every enqueue fact of `records` by its body hashes.
    pub(super) fn unique_enqueue(
        &self,
        records: &[Fact],
        enqueues: &BodyIndex,
        body: &[String],
    ) -> bool {
        enqueues
            .candidates(body)
            .into_iter()
            .filter(|&at| self.contains(records[at].range.0))
            .take(2)
            .count()
            == 1
    }
}
