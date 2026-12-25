use super::*;

/// The growth alarm of a retired source, naming the cleanup its cursor records, if any.
pub(super) fn regrowth_alarm<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
    writer: &mut ChannelWriter<P, L, A>,
    source: SourceId,
) {
    let audit = (writer.store().cursor(&source)).and_then(|c| c.transition_cleanup.as_ref());
    let cleanup_history = audit.map(|audit| audit.job_id.clone());
    writer.alarm(WriterAlarm::RetiredSourceGrew {
        source,
        cleanup_history,
    });
}

#[cfg(any(test, feature = "test-support"))]
impl<B: BindingEvents> Sources<B> {
    pub(crate) fn transition_provider(&self) -> ShadowProvider {
        self.provider
    }
}
