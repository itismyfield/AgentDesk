use super::{BindingEvents, CapturedRecord, Lookup, OfferLog, SourceId, Sources};
use crate::services::tui_o::writer::{
    actor::native_input::NativePort,
    input_facts::native::{
        Observation,
        terminal::{self, RawWitness, Tail},
        with_devices,
    },
};

impl<B: BindingEvents> Sources<B> {
    #[cfg(any(test, feature = "test-support"))]
    pub fn raw_tail(&self, source: &SourceId) -> Option<Tail> {
        self.capture_raw_tail(source)
    }

    fn capture_raw_tail(&self, source: &SourceId) -> Option<Tail> {
        let reader = self.readers.iter().find(|r| &r.source == source)?;
        let capture = reader
            .capture
            .as_ref()
            .filter(|_| reader.pending.is_none())?;
        let seed = self.native_seed(source)?.projection().ok()?;
        let fingerprint = capture.fingerprint().ok()?;
        let buffered = !capture.tail().is_empty() && fingerprint.len == capture.read_through();
        (buffered && seed.through() == capture.captured_through()).then(|| Tail {
            through: seed.through(),
            prefix_hash: capture.prefix_hash(),
            digest: blake3::hash(capture.tail()).to_hex().to_string(),
            fingerprint,
        })
    }

    pub(super) fn reuse_raw_witness<'a>(
        &self,
        source: &SourceId,
        raw: &'a RawWitness,
    ) -> Option<&'a RawWitness> {
        (self.capture_raw_tail(source).as_ref() == Some(&raw.tail)).then_some(raw)
    }

    pub(super) async fn raw_closer(
        &mut self,
        log: &mut OfferLog,
        port: &NativePort,
        source: &SourceId,
        record: &CapturedRecord,
        observed: &Observation,
        current: impl FnOnce(&[u64]) -> bool,
    ) -> Option<(Observation, RawWitness)> {
        let tail = self.capture_raw_tail(source)?;
        let reader = self.readers.iter().find(|r| &r.source == source)?;
        terminal::raw_closer(&observed.binding, reader.capture.as_ref()?.tail()).ok()?;
        let native = self.native.as_ref()?;
        let origin = self
            .native_origin(log, source, record, Lookup::First)
            .ok()?;
        let snapshot = port.inner.snapshot(origin).await.ok()?;
        for ticket in snapshot.registrations.iter() {
            let ticket = with_devices(ticket.clone(), &observed.devices);
            let receipted = ticket.candidate && !ticket.receipts.is_empty();
            let Some(held) = ticket.ticket.source.clone().filter(|_| receipted) else {
                continue;
            };
            if !ticket.matches(&observed.binding) {
                continue;
            }
            let Ok(origin) = self.native_origin(log, source, record, Lookup::Ticket(&held.target))
            else {
                continue;
            };
            let mut offered = observed.clone();
            offered.binding_seq = origin.binding_seq;
            let proof = port
                .inner
                .terminal(offered, ticket, tail.clone(), origin.clone());
            let raw = match proof.await {
                Ok(raw) => raw,
                Err(error) => {
                    tracing::debug!(channel=self.channel, %error, "native terminal proof held");
                    continue;
                }
            };
            let snapshot = port.inner.snapshot(origin.clone()).await.ok()?;
            let closed = native
                .observe(
                    (self.channel, &observed.devices),
                    source,
                    &origin,
                    &snapshot,
                    Some(&raw),
                    current,
                )
                .await;
            return closed.ok().map(|(closed, _)| (closed, raw));
        }
        None
    }
}
