//! Test-only entry points to the actor's private state, for tests outside this crate layer.

use super::*;
use crate::services::tui_o::shadow::{CapturedRecord, SourceId};
use crate::services::tui_o::store::ledger::input_notices::NoticeEvidence;
use crate::services::tui_o::writer::input_notices::NoticeOrigin;

pub const WAIT_LIMIT_FOR_TEST: Duration = WAIT_LIMIT;

#[cfg(unix)]
impl<B: BindingEvents> Sources<B> {
    pub fn native_reply_for_test(&self, coord: super::super::reply_anchor::Coord) -> Option<u64> {
        match self.reply_anchors()?.resolve(&coord) {
            super::super::reply_anchor::Reply::To { binding, .. } => Some(binding.anchor),
            _ => None,
        }
    }
}

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink, B: BindingEvents> Actor<P, L, A, B> {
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
            sources,
            bindings,
            notice: None,
            waiting: Waiting::default(),
            clock: (tokio::time::Instant::now(), chrono::Utc::now()),
        }
    }

    pub fn writer_for_test(&self) -> &ChannelWriter<P, L, A> {
        &self.writer
    }

    pub fn writer_mut_for_test(&mut self) -> &mut ChannelWriter<P, L, A> {
        &mut self.writer
    }

    /// Shares a native anchor view of `source` analysed through `through`; the returned call settles
    /// it `by` bytes further, under the same key when `by` repeats as a stopped native reader does.
    pub fn stalled_native_anchors_for_test(
        &mut self,
        source: &SourceId,
        through: u64,
    ) -> Box<dyn Fn(u64)> {
        let anchors = super::super::reply_anchor::Anchors::default();
        anchors.track(source);
        let key = move |by: u64| (through + by, "stalled".to_owned());
        assert!(anchors.settle(source, key(0), || Ok(Vec::new())));
        self.writer.attach_reply_anchors(anchors.clone());
        let source = source.clone();
        Box::new(move |by| assert!(anchors.settle(&source, key(by), || Ok(Vec::new()))))
    }

    #[cfg(unix)]
    pub fn answer_notices_for_test(
        &mut self,
        owner: impl Fn(&str) -> super::native_input::NoticeOwner + Send + Sync + 'static,
    ) {
        let lookup: super::super::input_notices::NativeNoticeLookup =
            std::sync::Arc::new(move |_, _, input_uuid, _| Ok(owner(input_uuid)));
        self.deriver.native_notices(Some(lookup.clone()));
        self.writer.native_notices = Some(lookup);
    }

    pub fn deriver_mut_for_test(&mut self) -> &mut UnitDeriver {
        &mut self.deriver
    }

    pub fn notice_origin_for_test(
        &self,
        source: &SourceId,
        record: &CapturedRecord,
    ) -> Result<NoticeOrigin, String> {
        self.sources.notice_origin(source, record)
    }

    pub fn derive_scoped_for_test(
        &mut self,
        record: &CapturedRecord,
        source: &SourceId,
        version: u32,
        origin: Result<NoticeOrigin, String>,
        logical_session: impl Fn() -> Option<String>,
    ) -> Vec<Derived> {
        self.deriver
            .derive_scoped(record, source, version, origin, logical_session)
    }

    pub fn applied_restart_ends_for_test(&mut self) -> usize {
        self.deriver.restart_projection().applied.len()
    }

    pub fn start_notice_migration_for_test(&mut self) -> bool {
        self.start_notice_migration()
    }

    pub fn take_notice_evidence_for_test(&mut self) -> Vec<NoticeEvidence> {
        self.deriver.take_notice_evidence()
    }

    pub fn owed_for_test(&self) -> &VecDeque<Derived> {
        &self.owed
    }

    pub fn owed_mut_for_test(&mut self) -> &mut VecDeque<Derived> {
        &mut self.owed
    }

    pub fn waiting_ready_for_test(&self) -> &HashMap<(UnitKey, u32), tokio::time::Instant> {
        &self.waiting.ready
    }

    pub fn waiting_incident_for_test(&self) -> Option<&str> {
        self.waiting.incident.as_deref()
    }

    /// Loads the restart projection into the actor's deriver, as the actor's start does.
    pub async fn refresh_for_test(&mut self, provider: ShadowProvider) -> Result<(), WriterAlarm> {
        let bindings = self.bindings.as_ref();
        super::super::restart_end::refresh(&mut self.writer, &mut self.deriver, bindings, provider)
            .await?;
        let openers = self.deriver.restart_projection().failed_openers();
        self.sources.install_failures(openers);
        Ok(())
    }

    /// Restores the actor's sources into its writer, deriver and owed queue.
    pub fn resume_sources_for_test(&mut self) -> Result<(), WriterAlarm> {
        self.deriver.track_owed_coords();
        self.sources
            .resume(&mut self.writer, &mut self.deriver, &mut self.owed)
    }

    pub fn observe_waiting_for_test(&mut self, restored: bool) {
        self.observe_waiting(restored);
    }

    pub async fn deliver_owed_for_test(&mut self, progress: &super::super::progress::Publisher) {
        self.deliver_owed(progress, false).await;
    }

    pub async fn expire_sources_for_test(&mut self, now: std::time::SystemTime) {
        self.expire_sources(now).await;
    }

    pub fn progress_for_test(&mut self) -> super::super::progress::ChannelProgress {
        self.progress()
    }

    /// The debt term of the idle poll's skip decision.
    pub fn debt_waits_for_test(&mut self) -> bool {
        self.debt_waits()
    }

    pub fn undelivered_for_test(&mut self, asked: u64) -> Option<Undelivered> {
        self.undelivered(asked)
    }

    pub fn spool_queue_debt_for_test(&mut self) -> usize {
        self.writer
            .posts_in_flight()
            .expect("the channel's POSTs in flight are not counted");
        let retry = usize::from(self.writer.has_local_retry());
        let queued = if self.sources.transition_provider() == ShadowProvider::Claude
            && self.notice_raw_independent()
        {
            0
        } else {
            self.owed.len() + self.notice_debt_open()
        };
        queued + retry
    }

    pub fn read_sources_for_test(&mut self) -> Vec<UnitKey> {
        self.read_sources()
    }

    pub fn collect_settled_for_test(&mut self) {
        self.collect_settled(self.utc_now().into(), true);
    }
}

#[cfg(unix)]
impl native_input::NativePort {
    pub fn project_notice_for_test(
        &self,
        channel: u64,
        record: &CapturedRecord,
        origin: NoticeOrigin,
    ) -> Result<Option<String>, String> {
        let mut projection = super::super::input_notices::Projection::for_tests();
        projection.native = Some(self.notice_lookup());
        projection
            .project(channel, ShadowProvider::Claude, record, Ok(origin))
            .map(|piece| piece.map(|piece| piece.payload))
    }
}
