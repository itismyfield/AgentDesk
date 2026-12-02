//! Test-only entry points to the actor's private state, for tests outside this crate layer.

use super::*;

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink, B: BindingEvents> Actor<P, L, A, B> {
    /// An actor over `writer` with nothing owed, no transition receiver and no verified log.
    pub fn new_for_test(
        writer: ChannelWriter<P, L, A>,
        deriver: UnitDeriver,
        sources: Sources<B>,
        bindings: Arc<B>,
    ) -> Self {
        Self {
            replay_deferred: false,
            writer,
            deriver,
            owed: VecDeque::new(),
            verified: None,
            sources,
            bindings,
            transitions: transition::Transitions::new(None, watch::channel(false).1),
            notice: None,
            waiting: Waiting::default(),
            clock: (tokio::time::Instant::now(), chrono::Utc::now()),
            scope_hold: None,
            boot_previous_nonce: None,
        }
    }

    pub fn writer_for_test(&self) -> &ChannelWriter<P, L, A> {
        &self.writer
    }

    pub fn writer_mut_for_test(&mut self) -> &mut ChannelWriter<P, L, A> {
        &mut self.writer
    }

    pub fn deriver_mut_for_test(&mut self) -> &mut UnitDeriver {
        &mut self.deriver
    }

    pub fn owed_for_test(&self) -> &VecDeque<Derived> {
        &self.owed
    }

    pub fn owed_mut_for_test(&mut self) -> &mut VecDeque<Derived> {
        &mut self.owed
    }

    /// Loads the restart projection into the actor's deriver, as the actor's start does.
    pub async fn refresh_for_test(&mut self, provider: ShadowProvider) -> Result<(), WriterAlarm> {
        let bindings = self.bindings.as_ref();
        super::super::restart_end::refresh(&mut self.writer, &mut self.deriver, bindings, provider)
            .await
    }

    /// Restores the actor's sources into its writer, deriver and owed queue.
    pub fn resume_sources_for_test(&mut self) -> Result<(), WriterAlarm> {
        self.sources
            .resume(&mut self.writer, &mut self.deriver, &mut self.owed)
    }

    pub async fn deliver_owed_for_test(&mut self, progress: &super::super::progress::Publisher) {
        self.deliver_owed(progress).await;
    }

    pub fn collect_settled_for_test(&mut self) {
        self.collect_settled();
    }

    pub fn progress_for_test(&mut self) -> super::super::progress::ChannelProgress {
        self.progress()
    }

    pub fn read_sources_for_test(&mut self) -> Vec<UnitKey> {
        self.read_sources()
    }
}
