use super::*;

pub(super) fn reopened(
    store: &mut ChannelStore,
    provider: ShadowProvider,
    channel: u64,
    cursor: &Cursor,
) -> Result<(), WriterAlarm> {
    if cursor.missing_parked_warned_through.is_some() {
        store
            .set_missing_parked_warning(&cursor.source, None)
            .map_err(halted("clear missing park warning"))?;
    }
    log_source_parked(provider, channel, &cursor.source, None);
    Ok(())
}

impl<B: BindingEvents> Sources<B> {
    pub(super) fn park_missing<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        index: usize,
        unsealed: bool,
    ) -> Result<bool, WriterAlarm> {
        let reader = &self.readers[index];
        let store = writer.store();
        let Some(cursor) = store.cursor(&reader.source) else {
            return Ok(false);
        };
        let superseded = self.current.historical(&reader.source);
        if cursor.retired
            || (!superseded && self.archived_source(&reader.source))
            || reader.drain_to.is_some()
            || !(superseded || self.producer_absent)
            || (!superseded && unsealed)
            || !matches!(
                Fingerprint::path(&reader.source),
                Err((SourceAnomalyKind::Missing, _))
            )
        {
            return Ok(false);
        }
        if cursor.missing_parked_warned_through.is_none() {
            let through = Some(cursor.captured_through);
            log_source_parked(self.provider, self.channel, &reader.source, through);
            store
                .set_missing_parked_warning(&reader.source, through)
                .map_err(halted("save missing park warning"))?;
        }
        self.readers[index].parked = true;
        Ok(true)
    }
}
