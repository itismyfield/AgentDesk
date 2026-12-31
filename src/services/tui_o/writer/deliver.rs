use std::collections::{BTreeMap, HashMap};
use std::future::{Future, poll_fn};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};
use std::task::Poll;
use std::time::Duration;

use futures::FutureExt;
use tokio::sync::{oneshot, watch};

use super::confirm::{self, Verdict};
use super::pieces::{Derived, ImageAttachment, PieceWork};
use super::{AlarmSink, DeliveryLease, DiscordPort, PostOutcome, SeenMessage, WriterAlarm};
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::repost::admission::OriginalGate;
use crate::services::tui_o::repost::dispatch::{DispatchPermit, RepostWriter, ids_for_key};
use crate::services::tui_o::repost::o_piece_delivery::PieceKey;
use crate::services::tui_o::repost::projection::ReceiptOverlay;
use crate::services::tui_o::repost::runner::{RepostHook, TurnWriter};
use crate::services::tui_o::repost::send::{DispatchReport, RepostEnvelope, WireOutcome};
use crate::services::tui_o::shadow::{ShadowProvider, SourceId, UnitKey, UnitKind};
use crate::services::tui_o::store::ChannelStore;
use crate::services::tui_o::store::ledger::{
    LedgerEntry, LedgerState, LocalRetryMark, PieceDisposition, PieceOutcome, PieceRecord,
    PreparedNotice, SettledCoord, Unsent,
};

use crate::services::turn_summary_line::{INTERRUPTED_TITLE, NEW_CHAT_TITLE, Outcome};

fn presentation(
    key: &UnitKey,
    notice: Option<PreparedNotice>,
) -> (bool, Option<&'static str>, Option<u64>) {
    let end = notice.map(PreparedNotice::outcome);
    let body = key.kind == UnitKind::Body;
    let title = match end.filter(|_| body || key.is_turn_summary()) {
        Some(Outcome::ModelUnavailable) => Some("모델 확인"),
        Some(Outcome::Cancelled | Outcome::Interrupted) => Some(INTERRUPTED_TITLE),
        Some(Outcome::Completed) => Some(NEW_CHAT_TITLE),
        Some(_) => Some("답변 확인"),
        None => None,
    };
    (body, title, notice.and_then(PreparedNotice::resend_to))
}

mod card_edits;
#[path = "input_notices/migration.rs"]
mod notice_migration;
#[path = "input_notices/retry.rs"]
mod notice_retry;
mod prepared;
mod repost;
#[cfg(any(test, feature = "test-support"))]
mod test_access;
mod usage_footer;
#[cfg(any(test, feature = "test-support"))]
pub use test_access::{forget_posted_for_tests, last_posted, note_posted_for_tests};

pub const POST_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Done,
    LeaseBusy,
    NoGateway,
    Stopped,
    Withheld,
}

static LAST_POSTED: LazyLock<Mutex<HashMap<u64, u64>>> = LazyLock::new(Mutex::default);

pub fn seed_last_posted(channel: u64, ledger: &LedgerState) {
    let posted =
        (0..ledger.next_serial()).filter_map(|serial| match ledger.piece(serial)?.outcome {
            Some(PieceOutcome::Posted(msg_id)) => Some(msg_id),
            _ => None,
        });
    if let Some(msg_id) = posted.max() {
        note_posted(channel, msg_id);
    }
}

fn resend_waits((_, unsent): (u64, &PieceRecord)) -> bool {
    unsent
        .retry_due(super::local_retry::LOCAL_RETRY_DELAY)
        .is_some_and(|due| chrono::Utc::now() < due)
}

fn note_posted(channel: u64, msg_id: u64) {
    let mut posted = LAST_POSTED
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let last = posted.entry(channel).or_default();
    *last = (*last).max(msg_id);
}

type CountScope = (Option<PathBuf>, u64);
type Counts = Mutex<BTreeMap<CountScope, Weak<AtomicUsize>>>;

static POST_SCOPES: Counts = Mutex::new(BTreeMap::new());

fn shared_post_count(store: &ChannelStore) -> Arc<AtomicUsize> {
    let scope = (
        store.runtime_root().ok().map(Path::to_path_buf),
        store.init().channel,
    );
    let mut counts = POST_SCOPES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(count) = counts.get(&scope).and_then(Weak::upgrade) {
        return count;
    }
    counts.retain(|_, count| count.strong_count() != 0);
    let count = Arc::default();
    counts.insert(scope, Arc::downgrade(&count));
    count
}

struct Running(Arc<AtomicUsize>);

impl Running {
    fn start(count: Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(count)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

type Request = Pin<Box<dyn Future<Output = PostOutcome> + Send>>;

enum Started {
    Done(PostOutcome),
    Running(Request),
}

impl Started {
    fn poll(post: Request, running: Option<Running>, cx: &mut std::task::Context<'_>) -> Self {
        let mut request: Request = match running {
            Some(running) => Box::pin(post.map(move |outcome| {
                drop(running);
                outcome
            })),
            None => post,
        };
        match request.as_mut().poll(cx) {
            Poll::Ready(outcome) => Self::Done(outcome),
            Poll::Pending => Self::Running(request),
        }
    }
}

enum Refusal {
    Store {
        detail: String,
        unsent: Option<Box<Unsent>>,
    },
    Violation(String),
    Withheld(&'static str),
    Later,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StopCause {
    pub alarm: WriterAlarm,
    pub io: Option<std::io::ErrorKind>,
    pub unsent: Option<Unsent>,
}

struct LeaseReturn<H> {
    held: Option<H>,
    back: Option<oneshot::Sender<H>>,
}

impl<H> Drop for LeaseReturn<H> {
    fn drop(&mut self) {
        if let (Some(held), Some(back)) = (self.held.take(), self.back.take()) {
            let _ = back.send(held);
        }
    }
}

#[derive(Default)]
pub(super) struct StaleProgress {
    pub(super) answers: std::collections::HashSet<String>,
    pub(super) suspension: super::suspension::Suspension,
    pub(super) closed_through: HashMap<SourceId, u64>,
    pub(super) progress: [HashMap<String, Option<SettledCoord>>; 3],
    pub(super) excluded: usize,
}

pub(super) type StaleJudge = Box<
    dyn Fn(
            &mut ChannelStore,
            ShadowProvider,
            super::suspension::Suspension,
            &dyn Fn(&SourceId) -> bool,
        ) -> Result<StaleProgress, WriterAlarm>
        + Send
        + Sync,
>;

pub struct ChannelWriter<P, L, A> {
    pub(super) native_notices: Option<super::input_notices::NativeNoticeLookup>,
    pub(super) notice_cache: super::input_notices::admission::WorkCache,
    pub(super) notice_pending: super::input_notices::NoticePending,
    pub(super) notice_missing: std::collections::HashSet<UnitKey>,
    pub(super) boot: super::boot::Trace,
    pub(super) stale_backlog: Option<StaleProgress>,
    pub(super) confirmation_released: bool,
    pub(super) stale_judge: Option<StaleJudge>,
    pub(super) undecided: std::collections::HashSet<UnitKey>,
    pub(super) suspension: super::suspension::Suspension,
    channel: u64,
    first_live_serial: u64,
    store: ChannelStore,
    pub(super) retry_cycle: Option<super::local_retry::RetryCycle>,
    pub(super) gate: Arc<OwnershipGate>,
    port: Arc<P>,
    lease: L,
    pub(super) alarms: A,
    stopped: Option<StopCause>,
    paused: bool,
    posts: Option<Arc<AtomicUsize>>,
    repost: Option<Box<dyn RepostHook<Self>>>,
    repost_live: RepostLive,
    repost_stops: Vec<watch::Receiver<bool>>,
    receipts: ReceiptOverlay,
    reply_anchors: Option<super::reply_anchor::Anchors>,
    unanchored: Option<(crate::services::tui_o::shadow::SourceId, usize)>,
}

#[derive(Default)]
struct RepostLive(Arc<AtomicBool>);

impl Drop for RepostLive {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink> ChannelWriter<P, L, A> {
    pub fn new(
        store: ChannelStore,
        gate: Arc<OwnershipGate>,
        port: Arc<P>,
        lease: L,
        alarms: A,
    ) -> Self {
        Self::with_receipts(store, gate, port, lease, alarms, ReceiptOverlay::Disabled)
    }

    pub fn with_receipts(
        store: ChannelStore,
        gate: Arc<OwnershipGate>,
        port: Arc<P>,
        lease: L,
        alarms: A,
        receipts: ReceiptOverlay,
    ) -> Self {
        let channel = store.init().channel;
        let (stopped, paused) = (None, false);
        let posts = Some(shared_post_count(&store));
        let mut writer = Self {
            native_notices: None,
            notice_cache: Default::default(),
            notice_pending: HashMap::new(),
            notice_missing: Default::default(),
            boot: super::boot::Trace::new(channel, None, 0, 0),
            stale_backlog: None,
            confirmation_released: false,
            stale_judge: None,
            undecided: Default::default(),
            suspension: super::suspension::Suspension::default(),
            channel,
            first_live_serial: store.ledger().next_serial(),
            store,
            retry_cycle: None,
            gate,
            port,
            lease,
            alarms,
            stopped,
            paused,
            posts,
            repost: None,
            repost_live: RepostLive::default(),
            repost_stops: Vec::new(),
            receipts,
            reply_anchors: None,
            unanchored: None,
        };
        writer.exclude_stored_tool_results();
        let _ = writer.close_open_image();
        let ledger = writer.store.ledger();
        seed_last_posted(channel, ledger);
        let refused = writer.receipts.blocked(ledger);
        if let Some(detail) = ledger.violation().map(str::to_string) {
            writer.stop(WriterAlarm::LedgerViolation { detail });
        } else if let Some((serial, status)) = refused {
            tracing::warn!(
                channel,
                serial,
                status,
                "[tui_o] output blocked; fix the refusal and use /clear for a fresh session"
            );
            writer.stop(WriterAlarm::Blocked { serial, status });
        }
        writer
    }

    pub async fn hosted(
        store: ChannelStore,
        gate: Arc<OwnershipGate>,
        port: Arc<P>,
        lease: L,
        alarms: A,
        mut repost: Option<Box<dyn RepostHook<Self>>>,
    ) -> Self {
        let receipts = match repost.as_mut() {
            Some(turn) => turn.receipts().await,
            None => ReceiptOverlay::Disabled,
        };
        Self::with_receipts(store, gate, port, lease, alarms, receipts).with_repost(repost)
    }

    pub fn with_repost(mut self, hook: Option<Box<dyn RepostHook<Self>>>) -> Self {
        self.repost = hook;
        self
    }

    pub fn with_repost_stop(mut self, stop: watch::Receiver<bool>) -> Self {
        self.repost_stops.push(stop);
        self
    }

    pub(super) fn answers(
        &self,
        starting: Option<i64>,
        finished: &mut Option<super::pieces::FinishedAnswer>,
    ) {
        if let Some(start) = starting {
            self.port.answer_event(self.channel, start, None);
        }
        if let Some((start, through_ms, (key, index, text))) = finished.as_ref()
            && let Some((_, record)) = self.store.ledger().latest_piece(key, *index)
            && let Some(id) = match record.outcome {
                Some(PieceOutcome::Posted(id)) => Some(id),
                _ => self.receipts.message(record),
            }
        {
            let posted = super::PostedAnswer {
                id,
                text: text.clone(),
                through_ms: *through_ms,
                origin: None,
                after_turn_id: None,
            };
            self.port.answer_event(self.channel, *start, Some(posted));
            *finished = None;
        }
    }

    pub(super) fn stopping(&self) -> bool {
        self.repost_stops.iter().any(|stop| *stop.borrow())
    }

    pub(super) fn boot_capture_ready(&self) -> bool {
        self.stale_backlog
            .as_ref()
            .is_some_and(|boot| boot.caught_up(&self.store))
    }

    pub(super) fn record_stale(&mut self, unit: &UnitKey, coord: Option<SettledCoord>) -> Step {
        self.record(LedgerEntry::Excluded {
            unit_key: unit.clone(),
            reason: crate::services::tui_o::store::ledger::exclusion_reason::STALE_BACKLOG.into(),
            settled_coord: coord,
        })
        .map_or_else(
            |step| step,
            |()| {
                if let Some(boot) = &mut self.stale_backlog {
                    boot.excluded += 1;
                }
                Step::Done
            },
        )
    }

    pub fn store(&mut self) -> &mut ChannelStore {
        &mut self.store
    }

    pub(super) fn codex_profile_for_sessions(&self) -> fn(&std::path::Path) -> Option<String> {
        self.port.codex_profile_for_sessions()
    }

    pub(super) fn codex_subscription_check(&self) -> fn(&str) -> bool {
        self.port.codex_subscription_check()
    }

    pub(super) fn retry_state(
        &mut self,
    ) -> (&ChannelStore, Option<&mut super::local_retry::RetryCycle>) {
        (&self.store, self.retry_cycle.as_mut())
    }

    pub(super) fn resume_pieces(&self) -> Vec<(u64, PieceRecord)> {
        let ledger = self.store.ledger();
        let open = |piece: &PieceRecord| {
            let at = (&piece.unit_key, piece.piece_index);
            self.receipts.disposition(ledger, at.0, at.1) != PieceDisposition::Settled
        };
        let pieces = ledger.resume_pieces().filter(|(_, piece)| open(piece));
        pieces
            .map(|(serial, piece)| (serial, piece.clone()))
            .collect()
    }

    pub fn channel(&self) -> u64 {
        self.channel
    }

    pub(super) fn posts_in_flight(&self) -> Option<usize> {
        self.posts
            .as_ref()
            .map(|count| count.load(Ordering::SeqCst))
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.is_some()
    }

    pub fn stop_cause(&self) -> Option<&StopCause> {
        self.stopped.as_ref()
    }

    pub fn alarm(&self, alarm: WriterAlarm) {
        match alarm {
            WriterAlarm::Halted { .. } | WriterAlarm::HaltedMissingSource { .. } => {
                let serial = self.store.ledger().next_serial();
                let checkpoint = self.store.binding_checkpoint().ok().flatten();
                let seq = self.store.init().binding_floor(checkpoint).unwrap_or(0);
                self.alarms.raise_halt(self.channel, alarm, (serial, seq));
            }
            _ => self.alarms.raise(self.channel, alarm),
        }
    }

    pub(super) fn clear_alarm(&self, kind: &str) {
        self.alarms.clear_alarm(self.channel, kind);
    }

    pub fn halt_cleared(&self) {
        self.alarms.halt_cleared(self.channel);
    }

    pub fn waiting_cleared(&self) {
        self.alarms.waiting_cleared(self.channel);
    }

    pub fn reconcile_reader_count(&self, count: usize) {
        self.alarms.reconcile_reader_count(self.channel, count);
    }

    pub fn reconcile_retained_readers(&self, reading: usize, retained: &[super::RetainedReader]) {
        self.alarms
            .reconcile_retained_readers(self.channel, reading, retained);
    }

    pub fn reconcile_boundary_pending(&self, count: usize) {
        self.alarms.reconcile_boundary_pending(self.channel, count);
    }

    pub fn stop(&mut self, alarm: WriterAlarm) -> Step {
        self.stop_with(alarm, None)
    }

    fn stop_with(&mut self, alarm: WriterAlarm, unsent: Option<Unsent>) -> Step {
        self.repost_live.0.store(false, Ordering::SeqCst);
        if self.stopped.is_none() {
            self.stopped = Some(StopCause {
                alarm: alarm.clone(),
                io: self.store.io_failure(),
                unsent,
            });
            use adk_failure_policy::{Failure, resolve};
            let _ = resolve(Failure::IntegrityUnproved, |_| self.alarm(alarm));
        }
        Step::Stopped
    }

    pub(super) fn record(&mut self, entry: LedgerEntry) -> Result<(), Step> {
        let posted = match entry {
            LedgerEntry::Posted { serial, msg_id, .. } => Some((serial, msg_id)),
            _ => None,
        };
        if let Err(error) = self.store.append_ledger(entry) {
            return Err(self.stop(WriterAlarm::Halted {
                detail: format!("{error:?}"),
            }));
        }
        match self.store.ledger().violation().map(str::to_string) {
            Some(detail) => Err(self.stop(WriterAlarm::LedgerViolation { detail })),
            None => {
                if let Some((serial, msg_id)) = posted {
                    self.clear_alarm("unresolved");
                    self.boot.posted(self.store.ledger(), serial, msg_id);
                    note_posted(self.channel, msg_id);
                    if let Some(piece) = self.store.ledger().piece(serial)
                        && piece.unit_key.provider == ShadowProvider::Claude
                    {
                        let key = &piece.unit_key;
                        if key.kind == UnitKind::Body
                            && key.native_key.ends_with("#safety_classifier")
                        {
                            self.port
                                .claude_turn_posted(self.channel, Some(&key.native_key));
                        } else if key.is_turn_summary() {
                            self.port.claude_turn_posted(self.channel, None);
                        }
                    }
                }
                Ok(())
            }
        }
    }

    pub async fn deliver(&mut self, item: &Derived) -> Step {
        self.deliver_at(item, None).await
    }

    pub(crate) async fn deliver_at(
        &mut self,
        item: &Derived,
        settled_coord: Option<SettledCoord>,
    ) -> Step {
        if self.is_stopped() {
            return Step::Stopped;
        }
        if let Err(step) = self.settle_open().await {
            return step;
        }
        if let Derived::Piece(piece) = item
            && let Some(step) = self.exclude_tool_result_at(&piece.unit_key, settled_coord.as_ref())
        {
            return step;
        }
        if self.has_local_retry() {
            return Step::LeaseBusy;
        }
        match item {
            Derived::SkipResumeChrome { at } => {
                use adk_failure_policy::{Disposition, Failure, resolve};
                let disposition = resolve(Failure::IsolatedItem, |alarm| {
                    tracing::warn!(
                        channel = self.channel,
                        at,
                        ?alarm,
                        "[tui_o] unplaced synthetic resume chrome skipped"
                    );
                    self.alarms
                        .raise(self.channel, WriterAlarm::ResumeChromeSkipped { at: *at });
                });
                if disposition == Disposition::SkipAndWarn {
                    Step::Done
                } else {
                    self.stop(WriterAlarm::SchemaBlocked {
                        reason: format!("unplaced synthetic row at {at}"),
                    })
                }
            }
            Derived::Blocked { reason } => self.stop(WriterAlarm::SchemaBlocked {
                reason: reason.clone(),
            }),
            Derived::Excluded { unit_key, .. }
                if self.store.ledger().excluded(unit_key).is_some() =>
            {
                Step::Done
            }
            Derived::Excluded { unit_key, reason } => {
                let (unit_key, reason) = (unit_key.clone(), reason.clone());
                self.record(LedgerEntry::Excluded {
                    unit_key,
                    reason,
                    settled_coord,
                })
                .map_or_else(|step| step, |()| Step::Done)
            }
            Derived::Piece(piece) => Box::pin(self.deliver_piece(piece, settled_coord)).await,
            Derived::Image(piece, attachment) => {
                Box::pin(self.deliver_image(piece, attachment, settled_coord)).await
            }
        }
    }

    pub(super) async fn send_piece(
        &mut self,
        piece: &PieceWork,
        local_retry: Option<LocalRetryMark>,
        approved: Option<u64>,
        settled_coord: Option<SettledCoord>,
    ) -> Step {
        self.send_prepared(piece, local_retry, approved, None, settled_coord)
            .await
    }

    async fn send_prepared(
        &mut self,
        piece: &PieceWork,
        local_retry: Option<LocalRetryMark>,
        approved: Option<u64>,
        attachment: Option<&ImageAttachment>,
        settled_coord: Option<SettledCoord>,
    ) -> Step {
        if let Some(step) = self.exclude_tool_result_at(&piece.unit_key, settled_coord.as_ref()) {
            return step;
        }
        let ledger = self.store.ledger();
        let origin = match ledger.latest_piece(&piece.unit_key, piece.index) {
            Some((serial, prior))
                if prior.needs_origin() && ledger.output_origin(serial).is_none() =>
            {
                let Some(scope) = self
                    .port
                    .output_scope()
                    .filter(|scope| scope.execution.is_some())
                else {
                    return Step::NoGateway;
                };
                let Some(anchor) = ledger.reply_to(serial) else {
                    return Step::Withheld;
                };
                match scope
                    .reply_origin(self.channel, anchor, &prior.payload)
                    .await
                {
                    Ok(Some(origin)) => Some(origin),
                    Ok(None) => return self.record_stale(&piece.unit_key, settled_coord),
                    Err(_) => return Step::LeaseBusy,
                }
            }
            Some((serial, _)) => ledger.output_origin(serial).cloned(),
            None => self
                .port
                .output_scope()
                .and_then(|scope| scope.stamp_for(self.channel)),
        };
        if !self.executed(origin.as_ref()) {
            return self.record_stale(&piece.unit_key, settled_coord);
        }
        let reply_to = match self.reply_for(piece).await {
            Ok(reply_to) => reply_to,
            Err(step) => return step,
        };
        let mut summary = piece.summary.map(PreparedNotice::Plain);
        if let Some((_, prior)) = self
            .store
            .ledger()
            .latest_piece(&piece.unit_key, piece.index)
        {
            summary = prior.summary;
        } else if let Some(
            outcome @ (Outcome::Failed
            | Outcome::ModelUnavailable
            | Outcome::AccountLimited
            | Outcome::AuthenticationFailed
            | Outcome::ConnectionFailed),
        ) = piece.summary
            && !piece.unit_key.native_key.ends_with("#safety_classifier")
            && let Some(super::reply_anchor::ReplyRef::At(coord)) = &piece.reply
            && let Some(message) = self
                .reply_anchors
                .as_ref()
                .and_then(|a| a.single_opener(coord))
            && self.port.verified_human_input(self.channel, message).await
        {
            summary = Some(PreparedNotice::Resend { outcome, message });
        }
        let (serial, anchor_id) = (
            self.store.ledger().next_serial(),
            self.store.ledger().anchor(),
        );
        let Some(held) = self.lease.try_acquire(self.channel, serial) else {
            return super::diagnostics::before_prepare(piece, "delivery_lease", Step::LeaseBusy);
        };
        let (gate, port, channel) = (Arc::clone(&self.gate), Arc::clone(&self.port), self.channel);
        let nonce = if attachment.is_none()
            && port.enforces_nonce()
            && (piece.unit_key.is_turn_summary()
                || PieceKey::new(piece.unit_key.clone(), piece.index).is_some())
        {
            ids_for_key(&piece.unit_key, piece.index).map(|ids| ids.nonce().to_owned())
        } else {
            None
        };
        let mut posts = self.posts.clone();
        let stops = self.repost_stops.clone();
        let boot = self.boot.clone();
        let native = self.native_notices.as_ref();
        let store = &mut self.store;
        let retry_cycle = &mut self.retry_cycle;
        let admitted = poll_fn(|cx| {
            Poll::Ready(gate.admit(|epoch| {
                if stops.iter().any(|stop| *stop.borrow())
                    || !super::local_retry::may_prepare(store, retry_cycle.as_mut(), piece, local_retry.as_ref())
                {
                    return Err(Refusal::Later);
                }
                super::input_notices::admission::admit_notice(piece, store, native, settled_coord.as_ref(), |store| {
                    let prepared = || LedgerEntry::Prepared {
                        tool_card_members: piece.tool_card_members.clone(),
                        summary,
                        notice_origin: piece.notice_origin.clone(),
                        serial,
                        unit_key: piece.unit_key.clone(),
                        piece_index: piece.index,
                        payload: piece.payload.clone(),
                        anchor_id,
                        epoch,
                        nonce: nonce.clone(),
                        local_retry: local_retry.clone(),
                        reply_to: Some(reply_to),
                    };
                    if attachment.is_some() {
                        store.append_ledger(prepared::image_attempt(piece)).map_err(|error| {
                            Refusal::Store { detail: format!("{error:?}"), unsent: None }
                        })?;
                    }
                    prepared::append_origins(store, serial, origin.clone(), reply_to)
                        .map_err(Refusal::Violation)?;
                    store
                        .append_ledger(prepared())
                        .map_err(|error| Refusal::Store {
                            detail: format!("{error:?}"),
                            unsent: Unsent::new(prepared()).map(Box::new),
                        })?;
                    if let Some(detail) = store.ledger().violation() {
                        return Err(Refusal::Violation(detail.to_string()));
                    }
                    if let Some(rejected_serial) = approved {
                        tracing::info!(channel, rejected_serial, serial, unit_key = ?piece.unit_key,
                            "[tui_o] operator approval consumed by Prepared");
                    }
                    let running = posts.take().map(Running::start);
                    let post: Request = match attachment {
                        Some(image) => Box::pin(port.post_unit_attachment(
                            channel, piece.payload.clone(), origin.clone(),
                            reply_to, image.bytes.clone(), image.filename.clone(),
                        )),
                        None => Box::pin(port.post_origin_reply(
                            channel, piece.payload.clone(), origin.clone(),
                            reply_to, nonce.clone(),presentation(&piece.unit_key, summary),
                        )),
                    };
                    boot.first_post(serial, epoch);
                    Ok(Started::poll(post, running, cx))
                }).unwrap_or_else(|reason| Err(match reason {
                    super::input_notices::admission::NoticeRefusal::Busy => {
                        Refusal::Withheld("input notice admission busy")
                    }
                    super::input_notices::admission::NoticeRefusal::OwnershipPending => {
                        Refusal::Withheld("input notice injection ownership pending")
                    }
                    super::input_notices::admission::NoticeRefusal::Withheld(reason) => {
                        tracing::info!(channel, reason, unit_key = ?piece.unit_key,
                            "[tui_o] input notice withheld before Prepared");
                        Refusal::Withheld("input notice admission withheld")
                    }
                    super::input_notices::admission::NoticeRefusal::Store(detail) => Refusal::Store { detail, unsent: None },
                    super::input_notices::admission::NoticeRefusal::Violation(detail) => Refusal::Violation(detail),
                }))
            }))
        })
        .await;
        let started = match admitted {
            None => {
                if !std::mem::replace(&mut self.paused, true) {
                    self.alarms.raise(channel, WriterAlarm::PausedNoGateway);
                }
                return super::diagnostics::before_prepare(
                    piece,
                    "gateway_not_owned",
                    Step::NoGateway,
                );
            }
            Some(Err(Refusal::Store { detail, unsent })) => {
                return self.stop_with(WriterAlarm::Halted { detail }, unsent.map(|u| *u));
            }
            Some(Err(Refusal::Violation(detail))) => {
                return self.stop(WriterAlarm::LedgerViolation { detail });
            }
            Some(Err(Refusal::Withheld(reason))) => {
                self.defer_notice_delivery(piece);
                #[cfg(any(test, feature = "test-support"))]
                super::input_notices::admission::count_notice_refusal(piece);
                tracing::info!(channel, reason, unit_key = ?piece.unit_key,
                    "[tui_o] verified piece withheld before Prepared");
                return Step::Withheld;
            }
            Some(Err(Refusal::Later)) => {
                return super::diagnostics::before_prepare(piece, "prepare_fence", Step::LeaseBusy);
            }
            Some(Ok(started)) => started,
        };
        if std::mem::take(&mut self.paused) {
            self.clear_alarm("paused_no_gateway");
        }
        let (outcome, held) = Self::finish_post(started, held, POST_TIMEOUT).await;
        let step = if attachment.is_some() {
            self.record_image_outcome(serial, outcome, settled_coord)
                .await
        } else {
            self.record_outcome(serial, &piece.payload, outcome, settled_coord)
                .await
        };
        drop(held);
        step
    }

    async fn finish_post(
        started: Started,
        held: L::Held,
        timeout: Duration,
    ) -> (PostOutcome, Option<L::Held>) {
        match started {
            Started::Done(outcome) => (outcome, Some(held)),
            Started::Running(request) => {
                let (back, returned) = oneshot::channel();
                let (held, back) = (Some(held), Some(back));
                let guard = LeaseReturn { held, back };
                let mut task = tokio::spawn(async move {
                    let _guard = guard;
                    request.await
                });
                let outcome = match tokio::time::timeout(timeout, &mut task).await {
                    Ok(Ok(outcome)) => outcome,
                    Ok(Err(join)) => PostOutcome::Uncertain(format!("post task ended: {join}")),
                    Err(_) => {
                        task.abort();
                        let _ = (&mut task).await;
                        PostOutcome::Uncertain("post timed out".into())
                    }
                };
                (outcome, returned.await.ok())
            }
        }
    }

    async fn record_post(&mut self, entry: LedgerEntry) -> Result<(), Step> {
        if let LedgerEntry::Posted { msg_id, .. } = &entry
            && let Some(scope) = self.port.output_scope()
            && let Err(error) = crate::db::agents::visible(
                &scope.pool,
                self.channel,
                &scope.provider,
                &[*msg_id],
                Some(self.port.bot_id()),
            )
            .await
        {
            return Err(self.stop(WriterAlarm::Halted {
                detail: error.to_string(),
            }));
        }
        self.record(entry)
    }

    pub(super) async fn settle_open(&mut self) -> Result<(), Step> {
        self.settle_open_at(None, true).await
    }

    async fn settle_open_at(
        &mut self,
        current: Option<(u64, SettledCoord)>,
        recovered: bool,
    ) -> Result<(), Step> {
        let ledger = self.store.ledger();
        let Some((serial, open)) = ledger.unresolved() else {
            return Ok(());
        };
        if open.unit_key.kind == crate::services::tui_o::shadow::UnitKind::ToolImage {
            return self.close_open_image();
        }
        let display = ledger.is_display(&open.unit_key);
        let missed = recovered && display && serial < self.first_live_serial;
        let (payload, anchor) = (open.payload.clone(), ledger.anchor());
        let earlier = (0..serial).filter_map(|index| ledger.piece(index));
        let echo = confirm::echo_text(&payload);
        let earlier_same_payload = earlier.clone().any(|piece| {
            matches!(
                piece.outcome,
                Some(
                    PieceOutcome::NotFound
                        | PieceOutcome::Ambiguous(_)
                        | PieceOutcome::Unresolved(_)
                )
            ) && confirm::echo_text(&piece.payload) == echo
        });
        let posted = earlier.rev().filter_map(|piece| match piece.outcome {
            Some(PieceOutcome::Posted(msg_id)) => Some(msg_id),
            _ => None,
        });
        let proof_ids: Vec<u64> = posted.take(confirm::PROOF_IDS).collect();
        let managed = self.repost.is_some()
            && open.local_retry.is_none()
            && PieceKey::new(open.unit_key.clone(), open.piece_index).is_some();
        let settle = || {
            confirm::settle(
                &*self.port,
                self.channel,
                anchor,
                &payload,
                earlier_same_payload,
                &proof_ids,
            )
        };
        let resume_summary =
            open.unit_key.is_turn_summary() && open.nonce.is_some() && self.port.enforces_nonce();
        let (verdict, blocked) = if missed && open.unit_key.kind == UnitKind::Tool {
            (
                Verdict::Unresolved("tool line missed at restart without message ID".into()),
                false,
            )
        } else if missed || recovered && (managed || resume_summary) {
            let verdict = if let Some(verdict) = confirm::scan_once(
                &*self.port,
                self.channel,
                anchor,
                &payload,
                earlier_same_payload,
            )
            .await
            {
                verdict
            } else if missed {
                Verdict::Unresolved("thinking missed at restart without message ID".into())
            } else if let Some(nonce) = open.nonce.clone()
                && self.port.enforces_nonce()
                && !earlier_same_payload
                && ledger.excluded(&open.unit_key).is_none()
                && (chrono::Duration::zero()..chrono::Duration::seconds(120))
                    .contains(&(chrono::Utc::now() - open.prepared_at))
            {
                let held = self
                    .lease
                    .try_acquire(self.channel, serial)
                    .ok_or(Step::LeaseBusy)?;
                let origin = ledger.output_origin(serial).cloned();
                let reply = ledger.reply_to(serial);
                let port = &self.port;
                let channel = self.channel;
                let gate = &self.gate;
                let stops = &self.repost_stops;
                let posts = &self.posts;
                let started = poll_fn(|cx| {
                    Poll::Ready(gate.admit(|_| {
                        if stops.iter().any(|stop| *stop.borrow()) {
                            return Err(Step::Withheld);
                        }
                        let request = port.post_origin_reply(
                            channel,
                            payload.clone(),
                            origin.clone(),
                            reply,
                            Some(nonce.clone()),
                            presentation(&open.unit_key, open.summary),
                        );
                        Ok(Started::poll(
                            Box::pin(request),
                            posts.clone().map(Running::start),
                            cx,
                        ))
                    }))
                })
                .await
                .ok_or(Step::NoGateway)??;
                let (outcome, _held) =
                    Self::finish_post(started, held, Duration::from_secs(4)).await;
                if matches!(&outcome, PostOutcome::Created(msg) if msg.author_id == self.port.bot_id())
                    || matches!(outcome, PostOutcome::Refused(_))
                {
                    return match Box::pin(self.record_outcome(serial, &payload, outcome, None))
                        .await
                    {
                        Step::Done => Ok(()),
                        step => Err(step),
                    };
                }
                Verdict::Unresolved("recovered POST unconfirmed".into())
            } else {
                Verdict::Unresolved("recovered POST requires repost evidence".into())
            };
            let blocked = matches!(verdict, Verdict::Unresolved(_));
            if blocked && !managed && !missed {
                settle().await
            } else {
                (verdict, blocked)
            }
        } else if open.unit_key.kind == UnitKind::InputNotice {
            confirm::settle_notice(
                &*self.port,
                self.channel,
                anchor,
                &payload,
                earlier_same_payload,
                &proof_ids,
                ledger.input_notices(),
            )
            .await
        } else {
            settle().await
        };
        let (entry, alarm) = match verdict {
            Verdict::Posted(msg_id) => (
                LedgerEntry::Posted {
                    serial,
                    msg_id,
                    tool_card_members: open.tool_card_members.clone(),
                    confirmation: None,
                    settled_coord: current
                        .filter(|(current, _)| *current == serial)
                        .map(|(_, coord)| coord),
                },
                None,
            ),
            Verdict::Ambiguous(candidates) => (
                LedgerEntry::Ambiguous { serial, candidates },
                Some(WriterAlarm::Ambiguous { serial }),
            ),
            Verdict::NotFound => (
                LedgerEntry::NotFound { serial },
                Some(WriterAlarm::NotFound { serial }),
            ),
            Verdict::Unresolved(reason) => {
                let alarm = WriterAlarm::Unresolved {
                    serial,
                    reason: reason.clone(),
                    stalls_output: !display && open.unit_key.kind == UnitKind::Body,
                };
                (LedgerEntry::Unresolved { serial, reason }, Some(alarm))
            }
        };
        self.record_post(entry).await?;
        self.confirmation_released |= blocked;
        if let Some(alarm) = alarm {
            if display {
                tracing::warn!(
                    channel = self.channel,
                    serial,
                    "[tui_o] display unconfirmed"
                );
            } else {
                self.alarms.raise(self.channel, alarm);
            }
        }
        Ok(())
    }
}

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink> RepostWriter for ChannelWriter<P, L, A> {
    type Lease = L::Held;

    fn restore_metadata(&self, key: &PieceKey, envelope: &mut RepostEnvelope) {
        let (origin, reply, end) = self.piece_origins(key);
        envelope.output_origin = origin;
        envelope.reply_to = reply;
        (_, envelope.title, envelope.resend_to) = presentation(key.unit(), end);
    }

    async fn settle_open(&mut self) -> bool {
        ChannelWriter::settle_open(self).await.is_ok() && self.store.ledger().unresolved().is_none()
    }

    fn guard(&self) -> Result<(), String> {
        if let Some(cause) = &self.stopped {
            return Err(format!("writer stopped: {:?}", cause.alarm));
        }
        if !self.repost_live.0.load(Ordering::SeqCst) {
            return Err("re-post is off".into());
        }
        if !self.live()() {
            return Err("re-post authority withdrawn".into());
        }
        Ok(())
    }

    fn try_lease(&self) -> Option<L::Held> {
        let serial = self.store.ledger().next_serial();
        self.lease.try_acquire(self.channel, serial)
    }

    fn gate(&self) -> Arc<OwnershipGate> {
        Arc::clone(&self.gate)
    }

    fn live(&self) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let live = Arc::clone(&self.repost_live.0);
        let stops = self.repost_stops.clone();
        Arc::new(move || live.load(Ordering::SeqCst) && stops.iter().all(|stop| !*stop.borrow()))
    }

    fn start_request(&self) -> Box<dyn Send> {
        Box::new(
            self.posts
                .as_ref()
                .map(|posts| Running::start(Arc::clone(posts))),
        )
    }

    fn prepare(&mut self, epoch: u64, permit: &DispatchPermit) -> Result<(), String> {
        if self.exclude_tool_result(permit.key().unit()).is_some() {
            return Err(super::pieces::TOOL_RESULT_INTERNAL.into());
        }
        let ledger = self.store.ledger();
        let (serial, anchor_id) = (ledger.next_serial(), ledger.anchor());
        let (origin, reply, summary) = self.piece_origins(permit.key());
        let tool_card_members = ledger
            .latest_piece(permit.key().unit(), permit.key().piece_index())
            .map(|(_, piece)| piece.tool_card_members.clone())
            .unwrap_or_default();
        prepared::append_origins(&mut self.store, serial, origin, reply)?;
        let prepared = || LedgerEntry::Prepared {
            tool_card_members: tool_card_members.clone(),
            summary,
            notice_origin: None,
            serial,
            unit_key: permit.key().unit().clone(),
            piece_index: permit.key().piece_index(),
            payload: permit.payload().to_owned(),
            anchor_id,
            epoch,
            nonce: None,
            local_retry: None,
            reply_to: Some(reply),
        };
        if let Err(error) = self.store.append_ledger(prepared()) {
            let detail = format!("{error:?}");
            let alarm = WriterAlarm::Halted {
                detail: detail.clone(),
            };
            self.stop_with(alarm, Unsent::new(prepared()));
            return Err(detail);
        }
        if let Some(detail) = self.store.ledger().violation().map(str::to_string) {
            self.stop(WriterAlarm::LedgerViolation {
                detail: detail.clone(),
            });
            return Err(detail);
        }
        Ok(())
    }

    fn record(&mut self, report: &DispatchReport) -> impl Future<Output = ()> + Send {
        let outcome = match &report.outcome {
            WireOutcome::Created(created) => PostOutcome::Created(SeenMessage {
                id: created.id,
                author_id: created.author_id,
                content: created.content.clone(),
            }),
            WireOutcome::Refused(status) => PostOutcome::Refused(*status),
            WireOutcome::Withheld(reason) => PostOutcome::Withheld(reason.clone()),
            other => PostOutcome::Uncertain(format!("{other:?}")),
        };
        async move {
            let Some((serial, open)) = self.store.ledger().unresolved() else {
                return;
            };
            if matches!(
                report.outcome,
                WireOutcome::Unsent(_) | WireOutcome::Throttled(_)
            ) && report.counted == 0
                && report.wire == report.throttled
            {
                let _ = self.record(LedgerEntry::NotSent {
                    serial,
                    retry_at: None,
                });
                return;
            }
            let payload = open.payload.clone();
            self.record_outcome(serial, &payload, outcome, None).await;
        }
    }
}

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink> TurnWriter for ChannelWriter<P, L, A> {
    fn channel(&self) -> u64 {
        self.channel
    }

    fn ledger(&mut self) -> &LedgerState {
        self.store.ledger()
    }

    fn withholds(&mut self, key: &PieceKey) -> bool {
        self.store.ledger().excluded(key.unit()).is_some()
            || self.withhold_thought(key.unit(), key.piece_index())
            || self.gate.current().epoch().is_some()
                && !self.executed(self.piece_origins(key).0.as_ref())
    }

    fn set_live(&self, live: bool) {
        let live = live && self.stopped.is_none();
        self.repost_live.0.store(live, Ordering::SeqCst);
    }
}
