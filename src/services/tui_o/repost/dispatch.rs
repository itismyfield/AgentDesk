//! One granted re-post send: the writer seam it needs, the permit that owns the spent slot, and
//! the dispatch that starts its request under the gate and then owns the request's timeout.

use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};

use sqlx::PgPool;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::identity::marker;
use super::o_piece_attempts::{self, AttemptResult, SlotGrant};
use super::o_piece_delivery::{self, LedgerError, PieceKey, Receipt, ReceiptMethod};
use super::send::{
    BoundedTransport, DispatchCounts, DispatchReport, RepostEnvelope, RepostIds, WireOutcome,
    hand_over,
};
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::writer::deliver::POST_TIMEOUT;

const MARKER_CANNOT_TRAVEL: &str = "the marker cannot travel";
const TOO_LITTLE_TIME: &str = "too little time left before the deadline";
const WRITER_NOT_LIVE: &str = "withdrawn before the Prepared";

/// What the channel's writer lends a re-post turn. The original path, Auto and an operator
/// resume all go through the same writer, so one channel has one open Prepared at a time.
pub trait RepostWriter {
    /// The channel's delivery lease; dropping it releases the lease.
    type Lease: Send + 'static;
    /// Settles an open Prepared of the channel; `false` while one is still open.
    fn settle_open(&mut self) -> impl Future<Output = bool> + Send;
    /// Writer stop, violation, exclusion, delivery_allowed, s3act availability and drain.
    fn guard(&self) -> Result<(), String>;
    fn output_origin(
        &self,
        _key: &PieceKey,
    ) -> Option<crate::services::cluster::intake_router_hook::owner_record::output::Artifact> {
        None
    }
    /// The anchor the piece's earlier serial replied to; a re-post replies to the same one.
    fn reply_to(&self, _key: &PieceKey) -> Option<u64> {
        None
    }

    fn try_lease(&self) -> Option<Self::Lease>;
    fn gate(&self) -> Arc<OwnershipGate>;
    /// Whether holder and run still let a request leave; read without the gate lock.
    fn live(&self) -> Arc<dyn Fn() -> bool + Send + Sync>;
    /// The shared POST count belongs to the request, including its retry waits and timeout.
    fn start_request(&self) -> Box<dyn Send> {
        Box::new(())
    }
    /// Appends this send's ordinary Prepared at `epoch`. Runs under the gate lock: no await.
    fn prepare(&mut self, epoch: u64, permit: &DispatchPermit) -> Result<(), String>;
    /// Records how a prepared send ended; `Unsent` withdraws the Prepared.
    fn record(&mut self, report: &DispatchReport) -> impl Future<Output = ()> + Send;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuardReason {
    Writer(String),
    LeaseBusy,
    NoGateway,
    Approval(String),
}

/// What a turn may do next. `Granted` is the only one that sends, and only through `start`.
#[derive(Debug)]
pub enum Admission<L> {
    Granted {
        permit: DispatchPermit,
        lease: L,
    },
    /// Not admitted: the existing single-shot path, once.
    LegacyOff,
    WaitForOpen,
    /// Wait for fresh evidence or recovery; nothing is sent.
    ObserveOnly,
    AlreadyResolved,
    CapReached,
    CapUnknown,
    GuardRejected(GuardReason),
}

/// The right to send one spent slot once. It owns the grant, so neither a re-read row nor a
/// copy can make another; only the runner builds it from a committed grant.
#[derive(Debug)]
pub struct DispatchPermit {
    grant: SlotGrant,
    payload: String,
    /// The wire deadline, counted from before the grant was asked.
    deadline: Instant,
}

impl DispatchPermit {
    pub(super) fn new(grant: SlotGrant, payload: String, deadline: Instant) -> Self {
        Self {
            grant,
            payload,
            deadline,
        }
    }

    pub(crate) fn key(&self) -> &PieceKey {
        self.grant.key()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn slot_for_test(&self) -> u8 {
        self.slot()
    }

    pub(crate) fn slot(&self) -> u8 {
        self.grant.slot()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn payload_for_test(&self) -> &str {
        self.payload()
    }

    pub(crate) fn payload(&self) -> &str {
        &self.payload
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum DispatchEnd {
    /// The gate was not owned at admission: no Prepared and no request. The slot stays spent.
    NotAdmitted,
    /// Withdrawn before any request; no Prepared unless the writer took one.
    Withdrawn(String),
    Sent(DispatchReport),
}

enum Run {
    Done(DispatchEnd),
    /// The request after its first poll, in a task that also holds the lease and the timeout.
    Running(JoinHandle<WireOutcome>, DispatchCounts),
}

/// Field order drops the request before its shared count, including on timeout or cancellation.
struct CountedRequest<F> {
    request: Pin<Box<F>>,
    _running: Box<dyn Send>,
}

impl<F: Future> Future for CountedRequest<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.request.as_mut().poll(cx)
    }
}

/// A started dispatch. Dropping it stops only the wait: the task still ends the request.
pub struct Started {
    grant: SlotGrant,
    envelope: Option<RepostEnvelope>,
    run: Run,
}

fn withdrawn(permit: DispatchPermit, reason: &str) -> Started {
    let run = Run::Done(DispatchEnd::Withdrawn(reason.into()));
    Started {
        grant: permit.grant,
        envelope: None,
        run,
    }
}

/// Under the gate: rechecks, appends the Prepared and polls the request once. The rest of the
/// request, its 429 waits and its timeout run in one task that holds the lease until it ends.
pub async fn start<W: RepostWriter>(
    writer: &mut W,
    permit: DispatchPermit,
    lease: W::Lease,
    transport: &impl BoundedTransport,
) -> Started {
    let Some(ids) = RepostIds::for_piece(&marker(permit.key())) else {
        return withdrawn(permit, MARKER_CANNOT_TRAVEL);
    };
    if permit.deadline.saturating_duration_since(Instant::now()) < POST_TIMEOUT {
        return withdrawn(permit, TOO_LITTLE_TIME);
    }
    let channel = permit.key().unit().channel_id;
    let mut envelope = RepostEnvelope::additional(channel, permit.payload.clone(), ids);
    envelope.output_origin = writer.output_origin(permit.key());
    envelope.reply_to = writer.reply_to(permit.key());
    {
        use crate::services::discord::outbound::notification_policy as policy;
        envelope.silent =
            policy::live_suppresses_push(channel, policy::unit_class(permit.key().unit().kind));
    }
    let gate = writer.gate();
    let admitted = Arc::new(AtomicU64::new(0));
    let (observed, writer_live, deadline) = (gate.subscribe(), writer.live(), permit.deadline);
    let epoch = Arc::clone(&admitted);
    // Checked before every request leaves; the gate is observed, never locked again.
    let live = Arc::new(move || {
        observed.borrow().epoch() == Some(epoch.load(Ordering::SeqCst))
            && writer_live()
            && Instant::now() < deadline
    });
    let (request, counts) = hand_over(transport, &envelope, live);
    let mut handed = Some(request);
    let mut request = None;
    let still_live = writer.live();
    let first = poll_fn(|cx| {
        Poll::Ready(gate.admit(|epoch| {
            if !still_live() {
                return Err(WRITER_NOT_LIVE.to_owned());
            }
            writer.prepare(epoch, &permit)?;
            admitted.store(epoch, Ordering::SeqCst);
            let running = writer.start_request();
            let handed = handed.take().expect("one request under the gate");
            let mut owned = Box::pin(CountedRequest {
                request: Box::pin(handed),
                _running: running,
            });
            let first = owned.as_mut().poll(cx);
            request = Some(owned);
            Ok(first)
        }))
    })
    .await;
    let run = match first {
        None => Run::Done(DispatchEnd::NotAdmitted),
        Some(Err(reason)) => Run::Done(DispatchEnd::Withdrawn(reason)),
        Some(Ok(Poll::Ready(outcome))) => Run::Done(DispatchEnd::Sent(counts.report(outcome))),
        Some(Ok(Poll::Pending)) => {
            let request = request.expect("the first poll created the request");
            let task = tokio::spawn(async move {
                let ended = tokio::time::timeout(POST_TIMEOUT, request).await;
                // The request is dropped, so aborted, before the lease goes.
                drop(lease);
                ended.unwrap_or(WireOutcome::TimedOut)
            });
            Run::Running(task, counts)
        }
    };
    Started {
        grant: permit.grant,
        envelope: Some(envelope),
        run,
    }
}

impl Started {
    /// Waits for the request, records it with the writer and settles the slot in PostgreSQL. A
    /// response that kept the marker also becomes the piece's receipt.
    pub async fn finish<W: RepostWriter>(
        self,
        writer: &mut W,
        pool: &PgPool,
    ) -> Result<DispatchEnd, LedgerError> {
        let end = match self.run {
            Run::Done(end) => end,
            Run::Running(task, counts) => {
                let outcome = task
                    .await
                    .unwrap_or_else(|join| WireOutcome::Uncertain(join.to_string()));
                DispatchEnd::Sent(counts.report(outcome))
            }
        };
        let result = match &end {
            DispatchEnd::NotAdmitted | DispatchEnd::Withdrawn(_) => AttemptResult::NotSent,
            DispatchEnd::Sent(report) => match &report.outcome {
                WireOutcome::Created(_) => AttemptResult::Created,
                WireOutcome::Refused(_) => AttemptResult::Rejected,
                WireOutcome::Throttled | WireOutcome::Unsent(_) => AttemptResult::NotSent,
                WireOutcome::Withheld(_) | WireOutcome::Uncertain(_) | WireOutcome::TimedOut => {
                    AttemptResult::Uncertain
                }
            },
        };
        if let DispatchEnd::Sent(report) = &end {
            writer.record(report).await;
        }
        o_piece_attempts::settle(pool, &self.grant, result).await?;
        if let (DispatchEnd::Sent(report), Some(envelope)) = (&end, &self.envelope)
            && let WireOutcome::Created(created) = &report.outcome
            && envelope.carries_marker(created)
        {
            let receipt = Receipt {
                key: self.grant.key().clone(),
                message_id: created.id,
                author_id: created.author_id,
                slot: Some(self.grant.slot()),
                method: ReceiptMethod::PostResponse,
            };
            o_piece_delivery::record_receipt(pool, &receipt).await?;
        }
        let key = self.grant.key();
        let channel = key.unit().channel_id;
        let slot = self.grant.slot();
        if let DispatchEnd::Sent(report) = &end {
            let (outcome, message_id, warn) = match &report.outcome {
                WireOutcome::Created(created) => ("created", Some(created.id), false),
                WireOutcome::Refused(_) => ("refused", None, true),
                WireOutcome::Throttled => ("throttled", None, true),
                WireOutcome::Uncertain(_) => ("uncertain", None, false),
                WireOutcome::Withheld(_) => ("withheld", None, false),
                WireOutcome::Unsent(_) => ("unsent", None, false),
                WireOutcome::TimedOut => ("timed_out", None, true),
            };
            let (wire, counted) = (report.wire, report.counted);
            if warn {
                tracing::warn!(
                    channel,
                    ?key,
                    slot,
                    wire,
                    counted,
                    outcome,
                    "[tui_o] re-post dispatch settled"
                );
            } else {
                tracing::info!(
                    channel,
                    ?key,
                    slot,
                    wire,
                    counted,
                    outcome,
                    message_id,
                    "[tui_o] re-post dispatch settled"
                );
            }
        } else if let DispatchEnd::Withdrawn(detail) = &end {
            let reason = match detail.as_str() {
                MARKER_CANNOT_TRAVEL => "marker_cannot_travel",
                TOO_LITTLE_TIME => "deadline_too_close",
                WRITER_NOT_LIVE => "writer_not_live",
                _ => "prepare_failed",
            };
            tracing::warn!(
                channel,
                ?key,
                slot,
                outcome = "withdrawn",
                reason,
                "[tui_o] re-post dispatch settled"
            );
        }
        Ok(end)
    }
}
