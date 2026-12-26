use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};

use sqlx::PgPool;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::identity::marker_for;
use super::o_piece_attempts::{self, AttemptResult, SlotGrant};
use super::o_piece_delivery::{self, LedgerError, PieceKey, Receipt, ReceiptMethod};
use super::send::{
    BoundedTransport, DispatchCounts, DispatchReport, RepostEnvelope, RepostIds, WireOutcome,
    hand_over,
};
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::{UnitKey, UnitKind};
use crate::services::tui_o::writer::deliver::POST_TIMEOUT;

const MARKER_CANNOT_TRAVEL: &str = "the marker cannot travel";
const TOO_LITTLE_TIME: &str = "too little time left before the deadline";
const WRITER_NOT_LIVE: &str = "withdrawn before the Prepared";

pub trait RepostWriter {
    type Lease: Send + 'static;
    fn settle_open(&mut self) -> impl Future<Output = bool> + Send;
    fn guard(&self) -> Result<(), String>;
    fn output_origin(
        &self,
        _key: &PieceKey,
    ) -> Option<crate::services::cluster::intake_router_hook::owner_record::output::Artifact> {
        None
    }
    fn reply_to(&self, _key: &PieceKey) -> Option<u64> {
        None
    }

    fn try_lease(&self) -> Option<Self::Lease>;
    fn gate(&self) -> Arc<OwnershipGate>;
    fn live(&self) -> Arc<dyn Fn() -> bool + Send + Sync>;
    fn start_request(&self) -> Box<dyn Send> {
        Box::new(())
    }
    fn prepare(&mut self, epoch: u64, permit: &DispatchPermit) -> Result<(), String>;
    fn record(&mut self, report: &DispatchReport) -> impl Future<Output = ()> + Send;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuardReason {
    Writer(String),
    LeaseBusy,
    NoGateway,
    Approval(String),
}

#[derive(Debug)]
pub enum Admission<L> {
    Granted { permit: DispatchPermit, lease: L },
    LegacyOff,
    WaitForOpen,
    ObserveOnly,
    AlreadyResolved,
    CapReached,
    CapUnknown,
    GuardRejected(GuardReason),
}

#[derive(Debug)]
pub struct DispatchPermit {
    grant: SlotGrant,
    payload: String,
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

    pub(crate) fn payload(&self) -> &str {
        &self.payload
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum DispatchEnd {
    NotAdmitted,
    Withdrawn(String),
    Sent(DispatchReport),
}

enum Run {
    Done(DispatchEnd),
    Running(JoinHandle<WireOutcome>, DispatchCounts),
}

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

pub struct Started {
    grant: SlotGrant,
    envelope: Option<RepostEnvelope>,
    run: Run,
}

pub(crate) fn ids_for_key(unit: &UnitKey, index: u32) -> Option<RepostIds> {
    RepostIds::for_piece(&marker_for(unit, index))
}

fn withdrawn(permit: DispatchPermit, reason: &str) -> Started {
    let run = Run::Done(DispatchEnd::Withdrawn(reason.into()));
    Started {
        grant: permit.grant,
        envelope: None,
        run,
    }
}

pub async fn start<W: RepostWriter>(
    writer: &mut W,
    permit: DispatchPermit,
    lease: W::Lease,
    transport: &impl BoundedTransport,
) -> Started {
    let key = permit.key();
    let Some(ids) = ids_for_key(key.unit(), key.piece_index()) else {
        return withdrawn(permit, MARKER_CANNOT_TRAVEL);
    };
    if permit.deadline.saturating_duration_since(Instant::now()) < POST_TIMEOUT {
        return withdrawn(permit, TOO_LITTLE_TIME);
    }
    let channel = key.unit().channel_id;
    let mut envelope = RepostEnvelope::additional(channel, permit.payload.clone(), ids);
    envelope.body = key.unit().kind == UnitKind::Body;
    envelope.output_origin = writer.output_origin(key);
    envelope.reply_to = writer.reply_to(key);
    let gate = writer.gate();
    let admitted = Arc::new(AtomicU64::new(0));
    let (observed, writer_live, deadline) = (gate.subscribe(), writer.live(), permit.deadline);
    let epoch = Arc::clone(&admitted);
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
                WireOutcome::Throttled(_) | WireOutcome::Unsent(_) => AttemptResult::NotSent,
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
                WireOutcome::Throttled(_) => ("throttled", None, true),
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
