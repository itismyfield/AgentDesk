use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use super::session_matcher::MatchedChannel;

mod frame;
mod frame_admission;
mod identity;
mod shutdown;
pub mod source_read_proof;
pub use shutdown::ShutdownOutcome;
mod terminal_resolution;
pub use frame::StreamFrame;
pub use frame_admission::RelayFrameRequest;
use frame_admission::try_send_frame_inner;
pub use identity::*;
pub use terminal_resolution::{DeliveryOutcome, RelaySinkOutcome};

pub const DEFAULT_RELAY_BUFFER: usize = 1024;

pub const TERMINAL_OUTCOME_RING_CAPACITY: usize = 64;

#[derive(Debug, Default)]
pub struct RelayMetrics {
    pub frames_received: AtomicU64,
    pub frames_delivered: AtomicU64,
    pub terminal_commits: AtomicU64,
    pub terminal_skips: AtomicU64,
    pub dropped_frames: AtomicU64,
    pub sink_errors: AtomicU64,
    last_delivered_sequence_plus_one: AtomicU64,
    last_dropped_sequence_plus_one: AtomicU64,
    last_sink_error_sequence_plus_one: AtomicU64,
    terminal_outcomes: Mutex<VecDeque<(u64, DeliveryOutcome)>>,
}

impl RelayMetrics {
    pub fn snapshot(&self) -> RelayMetricsSnapshot {
        RelayMetricsSnapshot {
            frames_received: self.frames_received.load(Ordering::Acquire),
            frames_delivered: self.frames_delivered.load(Ordering::Acquire),
            terminal_commits: self.terminal_commits.load(Ordering::Acquire),
            terminal_skips: self.terminal_skips.load(Ordering::Acquire),
            dropped_frames: self.dropped_frames.load(Ordering::Acquire),
            sink_errors: self.sink_errors.load(Ordering::Acquire),
            last_delivered_sequence: decode_sequence_marker(
                self.last_delivered_sequence_plus_one
                    .load(Ordering::Acquire),
            ),
            last_dropped_sequence: decode_sequence_marker(
                self.last_dropped_sequence_plus_one.load(Ordering::Acquire),
            ),
            last_sink_error_sequence: decode_sequence_marker(
                self.last_sink_error_sequence_plus_one
                    .load(Ordering::Acquire),
            ),
        }
    }

    pub(crate) fn record_terminal_outcome(&self, sequence: u64, outcome: DeliveryOutcome) {
        let mut ring = self
            .terminal_outcomes
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(existing) = ring.iter_mut().find(|(seq, _)| *seq == sequence) {
            existing.1 = outcome;
            return;
        }
        ring.push_back((sequence, outcome));
        while ring.len() > TERMINAL_OUTCOME_RING_CAPACITY {
            ring.pop_front();
        }
    }

    pub fn terminal_outcome_for_sequence(&self, sequence: u64) -> Option<DeliveryOutcome> {
        let ring = self
            .terminal_outcomes
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        ring.iter()
            .find(|(seq, _)| *seq == sequence)
            .map(|(_, outcome)| *outcome)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RelayMetricsSnapshot {
    pub frames_received: u64,
    pub frames_delivered: u64,
    pub terminal_commits: u64,
    pub terminal_skips: u64,
    pub dropped_frames: u64,
    pub sink_errors: u64,
    pub last_delivered_sequence: Option<u64>,
    pub last_dropped_sequence: Option<u64>,
    pub last_sink_error_sequence: Option<u64>,
}

fn encode_sequence_marker(sequence: u64) -> u64 {
    sequence.saturating_add(1)
}

fn decode_sequence_marker(marker: u64) -> Option<u64> {
    marker.checked_sub(1)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelaySendOutcome {
    pub sequence: Option<u64>,
    pub dropped_oldest: Option<RelayDroppedFrame>,
    pub closed: bool,
}

impl RelaySendOutcome {
    fn enqueued(sequence: u64, dropped_oldest: Option<RelayDroppedFrame>) -> Self {
        Self {
            sequence: Some(sequence),
            dropped_oldest,
            closed: false,
        }
    }

    fn closed() -> Self {
        Self {
            sequence: None,
            dropped_oldest: None,
            closed: true,
        }
    }

    pub fn is_alive(&self) -> bool {
        !self.closed
    }
}

#[async_trait]
pub trait RelaySink: Send + Sync + 'static {
    async fn deliver(&self, frame: &StreamFrame) -> Result<RelaySinkOutcome, RelaySinkError>;
}

#[derive(Debug, thiserror::Error)]
pub enum RelaySinkError {
    #[error("transient sink failure: {0}")]
    Transient(String),
    #[error("permanent sink failure: {0}")]
    Permanent(String),
}

#[cfg(any(test, feature = "test-support"))]
pub struct DiscardSink;

#[cfg(any(test, feature = "test-support"))]
#[async_trait]
impl RelaySink for DiscardSink {
    async fn deliver(&self, _frame: &StreamFrame) -> Result<RelaySinkOutcome, RelaySinkError> {
        Ok(RelaySinkOutcome::FrameAccepted)
    }
}

pub struct StreamRelayHandle {
    matched: MatchedChannel,
    queue: Arc<RelayFrameQueue>,
    shutdown: Arc<AtomicBool>,
    shutdown_notify: Arc<Notify>,
    metrics: Arc<RelayMetrics>,
    sequence: Arc<AtomicU64>,
    task: Option<JoinHandle<()>>,
}

#[derive(Clone)]
pub struct RelayProducer {
    matched: MatchedChannel,
    queue: Arc<RelayFrameQueue>,
    shutdown: Arc<AtomicBool>,
    metrics: Arc<RelayMetrics>,
    sequence: Arc<AtomicU64>,
}

impl RelayProducer {
    pub fn session_name(&self) -> &str {
        &self.matched.expected_session_name
    }

    pub fn metrics(&self) -> &Arc<RelayMetrics> {
        &self.metrics
    }

    pub fn is_alive(&self) -> bool {
        !self.shutdown.load(Ordering::Acquire)
    }

    pub fn try_send_frame(&self, payload: String) -> bool {
        self.try_send_frame_with_sequence(payload).is_alive()
    }

    pub fn try_send_frame_with_sequence(&self, payload: String) -> RelaySendOutcome {
        self.try_send_frame_with_sequence_and_identity(payload, None)
    }

    fn enqueue(
        &self,
        payload: String,
        terminal: Option<TerminalCommitFence>,
        identity: Option<RelayTurnIdentity>,
        range: Option<(u64, u64)>,
        relay_generation_mtime_ns: Option<i64>,
        relay_source_stamp: Option<SourceStamp>,
    ) -> RelaySendOutcome {
        self.try_send_request(RelayFrameRequest {
            payload,
            terminal,
            identity,
            range,
            generation: relay_generation_mtime_ns,
            stamp: relay_source_stamp,
            span: None,
            read_source: None,
        })
    }

    pub fn try_send_request(&self, request: RelayFrameRequest) -> RelaySendOutcome {
        try_send_frame_inner(
            &self.matched,
            &self.queue,
            &self.shutdown,
            &self.metrics,
            &self.sequence,
            request,
        )
    }

    pub fn try_send_frame_with_sequence_and_identity(
        &self,
        payload: String,
        frame_identity: Option<RelayTurnIdentity>,
    ) -> RelaySendOutcome {
        self.enqueue(payload, None, frame_identity, None, None, None)
    }

    pub fn try_send_terminal_frame_with_sequence(
        &self,
        payload: String,
        terminal: TerminalCommitFence,
    ) -> RelaySendOutcome {
        self.enqueue(payload, Some(terminal), None, None, None, None)
    }
}

impl std::fmt::Debug for RelayProducer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayProducer")
            .field("session", &self.matched.expected_session_name)
            .field("metrics", &self.metrics.snapshot())
            .finish()
    }
}

enum QueuePushResult {
    Enqueued,
    DroppedOldest(RelayDroppedFrame),
    Closed,
}

#[allow(clippy::large_enum_variant)]
enum QueuePopResult {
    Frame(StreamFrame),
    Empty,
    Closed,
}

struct RelayFrameQueue {
    inner: Mutex<RelayFrameQueueInner>,
    notify: Notify,
    capacity: usize,
}

#[derive(Default)]
struct RelayFrameQueueInner {
    frames: VecDeque<StreamFrame>,
    closed: bool,
}

impl RelayFrameQueue {
    fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(RelayFrameQueueInner::default()),
            notify: Notify::new(),
            capacity: capacity.max(1),
        }
    }

    fn push_drop_oldest(&self, frame: StreamFrame) -> QueuePushResult {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.closed {
            return QueuePushResult::Closed;
        }
        let dropped = if inner.frames.len() >= self.capacity {
            inner.frames.pop_front().map(RelayDroppedFrame::from_frame)
        } else {
            None
        };
        inner.frames.push_back(frame);
        drop(inner);
        self.notify.notify_one();
        if let Some(frame) = dropped {
            QueuePushResult::DroppedOldest(frame)
        } else {
            QueuePushResult::Enqueued
        }
    }

    fn pop_or_state(&self) -> QueuePopResult {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(frame) = inner.frames.pop_front() {
            QueuePopResult::Frame(frame)
        } else if inner.closed {
            QueuePopResult::Closed
        } else {
            QueuePopResult::Empty
        }
    }

    async fn recv(&self) -> Option<StreamFrame> {
        loop {
            match self.pop_or_state() {
                QueuePopResult::Frame(frame) => return Some(frame),
                QueuePopResult::Closed => return None,
                QueuePopResult::Empty => self.notify.notified().await,
            }
        }
    }

    fn try_pop(&self) -> Option<StreamFrame> {
        match self.pop_or_state() {
            QueuePopResult::Frame(frame) => Some(frame),
            QueuePopResult::Empty | QueuePopResult::Closed => None,
        }
    }

    fn close(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.closed = true;
        drop(inner);
        self.notify.notify_waiters();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalCommitFence {
    pub consumed_end: u64,
    pub turn_user_msg_id: u64,
    pub turn_started_at: String,
    pub turn_start_offset: Option<u64>,
}

impl StreamRelayHandle {
    pub fn matched(&self) -> &MatchedChannel {
        &self.matched
    }

    pub fn producer(&self) -> RelayProducer {
        RelayProducer {
            matched: self.matched.clone(),
            queue: self.queue.clone(),
            shutdown: self.shutdown.clone(),
            metrics: self.metrics.clone(),
            sequence: self.sequence.clone(),
        }
    }

    #[cfg(test)]
    pub fn is_running(&self) -> bool {
        !self.shutdown.load(Ordering::Acquire)
    }
}

impl std::fmt::Debug for StreamRelayHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamRelayHandle")
            .field("session", &self.matched.expected_session_name)
            .field("channel_id", &self.matched.channel_id)
            .field("metrics", &self.metrics.snapshot())
            .finish()
    }
}

pub fn spawn_stream_relay(matched: MatchedChannel, sink: Arc<dyn RelaySink>) -> StreamRelayHandle {
    spawn_stream_relay_with_buffer(matched, sink, DEFAULT_RELAY_BUFFER)
}

pub fn spawn_stream_relay_with_buffer(
    matched: MatchedChannel,
    sink: Arc<dyn RelaySink>,
    buffer: usize,
) -> StreamRelayHandle {
    let queue = Arc::new(RelayFrameQueue::new(buffer));
    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_notify = Arc::new(Notify::new());
    let metrics = Arc::new(RelayMetrics::default());

    let session_name = matched.expected_session_name.clone();
    let channel_id = matched.channel_id.clone();
    let task_metrics = metrics.clone();
    let task_shutdown = shutdown.clone();
    let task_shutdown_notify = shutdown_notify.clone();
    let task_queue = queue.clone();

    let task = tokio::spawn(async move {
        run_relay_loop(
            task_queue,
            sink,
            task_metrics,
            task_shutdown,
            task_shutdown_notify,
            session_name,
            channel_id,
        )
        .await;
    });

    StreamRelayHandle {
        matched,
        queue,
        shutdown,
        shutdown_notify,
        metrics,
        sequence: Arc::new(AtomicU64::new(0)),
        task: Some(task),
    }
}

async fn run_relay_loop(
    queue: Arc<RelayFrameQueue>,
    sink: Arc<dyn RelaySink>,
    metrics: Arc<RelayMetrics>,
    shutdown: Arc<AtomicBool>,
    shutdown_notify: Arc<Notify>,
    session_name: String,
    channel_id: String,
) {
    tracing::info!(
        session = %session_name,
        channel_id = %channel_id,
        "stream-relay entering"
    );
    loop {
        if shutdown.load(Ordering::Acquire) {
            tracing::debug!(
                session = %session_name,
                "stream-relay observed shutdown flag pre-select; draining and exiting"
            );
            drain_pending(&queue, &sink, &metrics, &session_name).await;
            break;
        }
        tokio::select! {
            _ = shutdown_notify.notified() => {
                tracing::debug!(
                    session = %session_name,
                    "stream-relay observed shutdown notify; draining and exiting"
                );
                drain_pending(&queue, &sink, &metrics, &session_name).await;
                break;
            }
            maybe_frame = queue.recv() => {
                let Some(frame) = maybe_frame else {
                    break;
                };
                if shutdown.load(Ordering::Acquire) {
                    tracing::debug!(
                        session = %session_name,
                        "stream-relay observed shutdown flag mid-loop; draining and exiting"
                    );
                    deliver_frame(&sink, &frame, &metrics, &session_name).await;
                    drain_pending(&queue, &sink, &metrics, &session_name).await;
                    break;
                }
                deliver_frame(&sink, &frame, &metrics, &session_name).await;
            }
        }
    }
    tracing::info!(
        session = %session_name,
        channel_id = %channel_id,
        metrics = ?metrics.snapshot(),
        "stream-relay exiting"
    );
}

async fn drain_pending(
    queue: &Arc<RelayFrameQueue>,
    sink: &Arc<dyn RelaySink>,
    metrics: &Arc<RelayMetrics>,
    session_name: &str,
) {
    while let Some(extra) = queue.try_pop() {
        deliver_frame(sink, &extra, metrics, session_name).await;
    }
}

async fn deliver_frame(
    sink: &Arc<dyn RelaySink>,
    frame: &StreamFrame,
    metrics: &Arc<RelayMetrics>,
    session_name: &str,
) {
    match sink.deliver(frame).await {
        Ok(outcome) => {
            metrics.frames_delivered.fetch_add(1, Ordering::AcqRel);
            metrics
                .last_delivered_sequence_plus_one
                .fetch_max(encode_sequence_marker(frame.sequence), Ordering::AcqRel);
            if outcome.terminal_delivered() {
                metrics.terminal_commits.fetch_add(1, Ordering::AcqRel);
                metrics.record_terminal_outcome(frame.sequence, DeliveryOutcome::Delivered);
            }
            if let Some((committed_to, persistence_recorded)) = outcome.terminal_fresh_delivered() {
                metrics.terminal_commits.fetch_add(1, Ordering::AcqRel);
                metrics.record_terminal_outcome(
                    frame.sequence,
                    DeliveryOutcome::FreshDelivered {
                        committed_to,
                        persistence_recorded,
                    },
                );
            }
            if outcome.terminal_not_delivered() {
                metrics.terminal_skips.fetch_add(1, Ordering::AcqRel);
                metrics.record_terminal_outcome(frame.sequence, DeliveryOutcome::NotDelivered);
            }
            if outcome.terminal_unknown() {
                metrics.record_terminal_outcome(frame.sequence, DeliveryOutcome::Unknown);
            }
        }
        Err(error) => {
            metrics.sink_errors.fetch_add(1, Ordering::AcqRel);
            metrics
                .last_sink_error_sequence_plus_one
                .fetch_max(encode_sequence_marker(frame.sequence), Ordering::AcqRel);
            tracing::warn!(
                session = %session_name,
                seq = frame.sequence,
                ?error,
                "stream-relay sink delivery failed; continuing (session-bound, not turn-bound)"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    mod shutdown_tests;
    use super::*;
    use crate::services::cluster::session_matcher::expected_rollout_path_for;
    use crate::services::provider::ProviderKind;
    use std::sync::Mutex;
    use std::time::Duration;

    impl StreamRelayHandle {
        fn metrics(&self) -> &Arc<RelayMetrics> {
            &self.metrics
        }

        fn try_send_frame(&self, payload: String) -> bool {
            self.producer().try_send_frame(payload)
        }

        fn try_send_frame_with_sequence(&self, payload: String) -> RelaySendOutcome {
            self.producer().try_send_frame_with_sequence(payload)
        }
    }

    #[derive(Default)]
    struct CapturingSink {
        frames: Mutex<Vec<StreamFrame>>,
        fail_next: AtomicBool,
    }

    impl CapturingSink {
        fn delivered(&self) -> Vec<StreamFrame> {
            self.frames.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl RelaySink for CapturingSink {
        async fn deliver(&self, frame: &StreamFrame) -> Result<RelaySinkOutcome, RelaySinkError> {
            if self.fail_next.swap(false, Ordering::AcqRel) {
                return Err(RelaySinkError::Transient("forced".into()));
            }
            self.frames.lock().unwrap().push(frame.clone());
            Ok(RelaySinkOutcome::FrameAccepted)
        }
    }

    struct BlockingSequenceSink {
        first_started: tokio::sync::Notify,
        unblock: tokio::sync::Notify,
        block_first: AtomicBool,
    }

    #[async_trait]
    impl RelaySink for BlockingSequenceSink {
        async fn deliver(&self, _frame: &StreamFrame) -> Result<RelaySinkOutcome, RelaySinkError> {
            if self.block_first.swap(false, Ordering::AcqRel) {
                self.first_started.notify_one();
                self.unblock.notified().await;
            }
            Ok(RelaySinkOutcome::FrameAccepted)
        }
    }

    struct FreshOutcomeSink {
        committed_to: Option<u64>,
        persistence_recorded: bool,
    }

    #[async_trait]
    impl RelaySink for FreshOutcomeSink {
        async fn deliver(&self, _frame: &StreamFrame) -> Result<RelaySinkOutcome, RelaySinkError> {
            Ok(RelaySinkOutcome::TerminalFreshDelivered {
                committed_to: self.committed_to,
                persistence_recorded: self.persistence_recorded,
            })
        }
    }

    fn matched_for(channel: &str) -> MatchedChannel {
        let session = ProviderKind::Claude.build_tmux_session_name(channel);
        MatchedChannel {
            channel_id: channel.to_string(),
            agent_id: "test-agent".to_string(),
            provider: ProviderKind::Claude,
            expected_session_name: session.clone(),
            expected_rollout_path: expected_rollout_path_for(&session),
        }
    }

    async fn flush_pending() {
        for _ in 0..32 {
            tokio::task::yield_now().await;
        }
    }

    async fn wait_until<F: FnMut() -> bool>(mut cond: F, label: &str) {
        for _ in 0..200 {
            if cond() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("timed out waiting for: {label}");
    }

    #[tokio::test]
    async fn delivers_every_frame_in_order() {
        let sink = Arc::new(CapturingSink::default());
        let handle = spawn_stream_relay(matched_for("c-x"), sink.clone());
        for i in 0..5 {
            assert!(handle.try_send_frame(format!("frame-{i}")));
        }
        flush_pending().await;
        let delivered = sink.delivered();
        assert_eq!(delivered.len(), 5);
        for (i, frame) in delivered.iter().enumerate() {
            assert_eq!(frame.payload, format!("frame-{i}"));
            assert_eq!(frame.sequence, i as u64);
            assert_eq!(frame.session_name, handle.matched().expected_session_name);
            assert_eq!(&frame.binding, handle.matched());
        }
        assert_eq!(handle.metrics().snapshot().frames_delivered, 5);
        assert_eq!(handle.metrics().snapshot().dropped_frames, 0);
        handle.shutdown().await;
    }

    #[tokio::test]
    async fn observe_stamp_is_additive_and_never_suppresses_transport() {
        let sink = Arc::new(CapturingSink::default());
        let handle = spawn_stream_relay(matched_for("c-observe"), sink.clone());
        let producer = handle.producer();
        let stamp = SourceStamp {
            epoch: SourceEpoch::from_observation(3),
            file: SourceFileIdentity::Unavailable,
            witness: SourceWitness {
                generation: None,
                spawn_nonce_hash: Some([3; 32]),
            },
        };
        assert!(
            producer
                .try_send_frame_with_source("observe".into(), None, 0, Some(stamp), None, None)
                .is_alive()
        );
        flush_pending().await;
        let delivered = sink.delivered();
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].payload, "observe");
        assert_eq!(delivered[0].relay_source_stamp, Some(stamp));
        handle.shutdown().await;
    }

    #[tokio::test]
    async fn terminal_frame_carries_consumed_end_and_turn_identity() {
        let sink = Arc::new(CapturingSink::default());
        let handle = spawn_stream_relay(matched_for("c-fence"), sink.clone());

        assert!(handle.try_send_frame("non-terminal".into()));
        let producer = handle.producer();
        let outcome = producer.try_send_terminal_frame_with_sequence(
            "result-bearing".into(),
            TerminalCommitFence {
                consumed_end: 512,
                turn_user_msg_id: 77,
                turn_started_at: "2026-06-04T00:00:00Z".to_string(),
                turn_start_offset: Some(64),
            },
        );
        assert!(outcome.is_alive());

        flush_pending().await;
        let delivered = sink.delivered();
        assert_eq!(delivered.len(), 2);

        assert_eq!(delivered[0].payload, "non-terminal");
        assert_eq!(delivered[0].terminal_consumed_end, None);
        assert_eq!(delivered[0].turn_user_msg_id, 0);
        assert_eq!(delivered[0].turn_started_at, "");
        assert_eq!(delivered[0].turn_start_offset, None);

        assert_eq!(delivered[1].payload, "result-bearing");
        assert_eq!(delivered[1].terminal_consumed_end, Some(512));
        assert_eq!(delivered[1].turn_user_msg_id, 77);
        assert_eq!(delivered[1].turn_started_at, "2026-06-04T00:00:00Z");
        assert_eq!(delivered[1].turn_start_offset, Some(64));

        handle.shutdown().await;
    }

    #[tokio::test]
    async fn backpressure_eviction_outcome_carries_victim_turn_identity() {
        let blocking_sink = Arc::new(BlockingSequenceSink {
            first_started: tokio::sync::Notify::new(),
            unblock: tokio::sync::Notify::new(),
            block_first: AtomicBool::new(true),
        });
        let handle = spawn_stream_relay_with_buffer(
            matched_for("c-evicted-identity"),
            blocking_sink.clone() as Arc<dyn RelaySink>,
            1,
        );

        assert_eq!(
            handle
                .try_send_frame_with_sequence("blocked-in-sink".into())
                .sequence,
            Some(0)
        );
        tokio::time::timeout(
            Duration::from_secs(1),
            blocking_sink.first_started.notified(),
        )
        .await
        .expect("first frame reaches blocked sink");

        let producer = handle.producer();
        let victim = producer.try_send_frame_with_sequence_and_identity(
            "victim".into(),
            Some(RelayTurnIdentity {
                turn_user_msg_id: 77,
                turn_started_at: "2026-06-04T00:00:00Z".to_string(),
                turn_start_offset: Some(64),
            }),
        );
        let newest = producer.try_send_frame_with_sequence_and_identity(
            "newest".into(),
            Some(RelayTurnIdentity {
                turn_user_msg_id: 88,
                turn_started_at: "2026-06-04T00:00:01Z".to_string(),
                turn_start_offset: Some(128),
            }),
        );

        assert_eq!(victim.sequence, Some(1));
        assert_eq!(newest.sequence, Some(2));
        let dropped = newest
            .dropped_oldest
            .as_ref()
            .expect("overflow should report the evicted victim frame");
        assert_eq!(dropped.sequence, 1);
        assert_eq!(dropped.turn_identity.turn_user_msg_id, 77);
        assert_eq!(
            dropped.turn_identity.turn_started_at.as_str(),
            "2026-06-04T00:00:00Z"
        );
        assert_eq!(dropped.turn_identity.turn_start_offset, Some(64));

        blocking_sink.unblock.notify_waiters();
        wait_until(
            || handle.metrics().snapshot().last_delivered_sequence == Some(2),
            "newest frame delivered",
        )
        .await;
        handle.shutdown().await;
    }

    #[tokio::test]
    async fn sequence_outcome_tracks_delivery_error_and_drop_sequences() {
        let sink = Arc::new(CapturingSink::default());
        sink.fail_next.store(true, Ordering::Release);
        let handle = spawn_stream_relay_with_buffer(matched_for("c-seq"), sink.clone(), 2);

        let first = handle.try_send_frame_with_sequence("will fail".into());
        let second = handle.try_send_frame_with_sequence("will deliver".into());
        assert_eq!(first.sequence, Some(0));
        assert_eq!(second.sequence, Some(1));
        wait_until(
            || handle.metrics().snapshot().last_delivered_sequence == Some(1),
            "second frame delivered",
        )
        .await;

        let snap = handle.metrics().snapshot();
        assert_eq!(snap.last_sink_error_sequence, Some(0));
        assert_eq!(snap.last_delivered_sequence, Some(1));
        handle.shutdown().await;

        let blocking_sink = Arc::new(BlockingSequenceSink {
            first_started: tokio::sync::Notify::new(),
            unblock: tokio::sync::Notify::new(),
            block_first: AtomicBool::new(true),
        });
        let drop_handle = spawn_stream_relay_with_buffer(
            matched_for("c-seq-drop"),
            blocking_sink.clone() as Arc<dyn RelaySink>,
            1,
        );
        assert_eq!(
            drop_handle
                .try_send_frame_with_sequence("blocked".into())
                .sequence,
            Some(0)
        );
        tokio::time::timeout(
            Duration::from_secs(1),
            blocking_sink.first_started.notified(),
        )
        .await
        .expect("first frame reaches blocked sink");
        let queued = drop_handle.try_send_frame_with_sequence("queued".into());
        let newest = drop_handle.try_send_frame_with_sequence("newest".into());
        assert_eq!(queued.sequence, Some(1));
        assert_eq!(newest.sequence, Some(2));
        assert_eq!(
            newest.dropped_oldest.as_ref().map(|frame| frame.sequence),
            Some(1)
        );
        assert_eq!(
            drop_handle.metrics().snapshot().last_dropped_sequence,
            Some(1)
        );
        blocking_sink.unblock.notify_waiters();
        wait_until(
            || drop_handle.metrics().snapshot().last_delivered_sequence == Some(2),
            "newest frame delivered",
        )
        .await;
        drop_handle.shutdown().await;
    }

    #[test]
    fn terminal_outcome_ring_carries_unknown() {
        let metrics = RelayMetrics::default();
        metrics.record_terminal_outcome(7, DeliveryOutcome::Unknown);
        assert_eq!(
            metrics.terminal_outcome_for_sequence(7),
            Some(DeliveryOutcome::Unknown),
            "Unknown is recorded and read back as an explicit cross-actor outcome"
        );
        assert_ne!(
            metrics.terminal_outcome_for_sequence(7),
            None,
            "Some(Unknown) (resolved-but-unconfirmed) is DISTINCT from None (not yet resolved)"
        );
        assert_eq!(metrics.terminal_outcome_for_sequence(8), None);
    }

    #[tokio::test]
    async fn confirmed_fresh_outcome_records_exact_terminal_resolution_not_sink_error() {
        for (committed_to, persistence_recorded) in [
            (Some(200), true),
            (Some(200), false),
            (None, true),
            (None, false),
        ] {
            let sink: Arc<dyn RelaySink> = Arc::new(FreshOutcomeSink {
                committed_to,
                persistence_recorded,
            });
            let handle = spawn_stream_relay(matched_for("c-fresh-resolution"), sink);
            let outcome = handle.try_send_frame_with_sequence("fresh".into());
            let sequence = outcome.sequence.expect("fresh frame sequence");
            wait_until(
                || {
                    handle
                        .metrics()
                        .terminal_outcome_for_sequence(sequence)
                        .is_some()
                },
                "fresh outcome recorded",
            )
            .await;

            assert_eq!(
                handle.metrics().terminal_outcome_for_sequence(sequence),
                Some(DeliveryOutcome::FreshDelivered {
                    committed_to,
                    persistence_recorded,
                })
            );
            let snapshot = handle.metrics().snapshot();
            assert_eq!(snapshot.sink_errors, 0);
            assert_eq!(snapshot.terminal_commits, 1);
            handle.shutdown().await;
        }
    }

    mod a0_characterization_tests {
        use super::super::RelaySinkOutcome;

        #[test]
        fn a0_only_terminal_delivered_is_a_delegation_success() {
            assert!(RelaySinkOutcome::TerminalDelivered.terminal_delivered());
            assert!(!RelaySinkOutcome::TerminalNotDelivered.terminal_delivered());
            assert!(!RelaySinkOutcome::TerminalUnknown.terminal_delivered());
            assert!(!RelaySinkOutcome::FrameAccepted.terminal_delivered());
        }
    }
}
