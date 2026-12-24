//! One channel's O actor: replays the spool, follows source binds, spools captured bytes and
//! delivers owed pieces in order. Capture goes on while the gateway is not Owned.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

use super::binding::BindingEvents;
use super::deliver::{ChannelWriter, Step, StopCause};
use super::pieces::{Derived, UnitDeriver};
use super::rotation::{Owe, Sources};
use super::{AlarmSink, DeliveryLease, DiscordPort, ReaderConfig, WriterAlarm, WriterConfig};
use crate::services::tui_o::shadow::{ShadowProvider, UnitKey};
use crate::services::tui_o::store::rotation::{Boundary, UnsettledCache};
use crate::services::tui_o::store::spool::source_key;
use crate::services::tui_prompt_dedupe::codex_verified::provenance::admission;

pub const POLL_INTERVAL: Duration = Duration::from_secs(1);
const WAIT_LIMIT: Duration = Duration::from_secs(300);

#[cfg(any(test, feature = "test-support"))]
pub fn spawn_if_enabled<P, L, A, B>(
    config: &WriterConfig,
    writer: ChannelWriter<P, L, A>,
    provider: ShadowProvider,
    bindings: Arc<B>,
    stop: watch::Receiver<bool>,
    resumed: watch::Sender<bool>,
) -> Option<JoinHandle<Option<StopCause>>>
where
    P: DiscordPort,
    L: DeliveryLease + 'static,
    A: AlarmSink + 'static,
    B: BindingEvents,
{
    let watches = (stop, resumed, watch::channel(None).0, Owing::default());
    native_input::spawn_native(config, None, writer, provider, bindings, watches, None)
}

#[cfg(any(test, feature = "test-support"))]
pub fn spawn_projecting<P, L, A, B>(
    config: &WriterConfig,
    readers: Option<ReaderConfig>,
    writer: ChannelWriter<P, L, A>,
    provider: ShadowProvider,
    bindings: Arc<B>,
    watches: (watch::Receiver<bool>, watch::Sender<bool>, Unsettled, Owing),
) -> Option<JoinHandle<Option<StopCause>>>
where
    P: DiscordPort,
    L: DeliveryLease + 'static,
    A: AlarmSink + 'static,
    B: BindingEvents,
{
    native_input::spawn_native(config, readers, writer, provider, bindings, watches, None)
}

/// After each poll the actor of a Herdr-configured channel publishes how many rotated-away
/// sources it has not retired yet; `None` while its store cannot be read, or for other channels.
pub type Unsettled = watch::Sender<Option<usize>>;

/// What a Herdr-configured or turn-mode channel's actor still owes Discord, as its last poll
/// read it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Undelivered {
    /// Derived items and pending local retries not delivered yet.
    pub owed: usize,
    /// Input notices included in `owed`, counting queued work and durable evidence once.
    pub notice_owed: usize,
    /// A `Prepared` piece without a recorded result.
    pub prepared: usize,
    /// Announced units whose sealing record is still to come.
    pub unsealed: usize,
    /// Active sources whose spooled cursor is behind the file's length.
    pub uncaptured: usize,
    pub torn_tails: Vec<crate::services::tui_o::shadow::SourceId>,
    /// Binds past the checkpoint not applied yet, and sources whose start waits on an operator.
    pub binding_pending: usize,
    /// The last read that had asked when this poll began; a read takes only a poll begun after it.
    pub asked: u64,
    /// Verified work not delivered yet, counted apart from `owed` as the stall position counts it.
    pub verified_work: usize,
    /// The channel's POSTs started and not ended.
    pub posting: usize,
    /// Each unretired, unparked source's path and how far its bytes are captured.
    pub captured: Vec<(std::path::PathBuf, (u64, u64), u64)>,
}

#[derive(Debug, Default)]
struct Asks {
    waiting: AtomicUsize,
    last: AtomicU64,
    wake: Notify,
}

/// Drain reads waiting on what a channel owes; its actor reads the store for them only meanwhile.
#[derive(Clone, Debug, Default)]
pub struct Demand(Arc<Asks>);

impl Demand {
    /// Counts one waiting read until the returned guard drops, numbered after every earlier read.
    pub fn want(&self) -> Wanting {
        self.0.waiting.fetch_add(1, Ordering::SeqCst);
        let asked = self.0.last.fetch_add(1, Ordering::SeqCst) + 1;
        self.0.wake.notify_one();
        Wanting(Arc::clone(&self.0), asked)
    }

    pub fn wanted(&self) -> bool {
        self.0.waiting.load(Ordering::SeqCst) > 0
    }

    /// The number of the last read that asked so far.
    pub fn asked(&self) -> u64 {
        self.0.last.load(Ordering::SeqCst)
    }
}

pub struct Wanting(Arc<Asks>, u64);

impl Wanting {
    /// This read's number; an answer stamped lower was computed before it asked.
    pub fn asked(&self) -> u64 {
        self.1
    }
}

impl Drop for Wanting {
    fn drop(&mut self) {
        self.0.waiting.fetch_sub(1, Ordering::SeqCst);
    }
}

/// After each poll in which a read waits on `demand`, a Herdr-configured channel's actor publishes
/// what it still owes; `None` while its store or a source cannot be read.
pub struct Owing {
    pub published: watch::Sender<Option<Undelivered>>,
    pub demand: Demand,
}

impl Default for Owing {
    fn default() -> Self {
        let published = watch::channel(None).0;
        let demand = Demand::default();
        Self { published, demand }
    }
}

pub mod native_input;

// Fields stay private to this module; only test builds may name the type (see the `use` below).
mod state {
    use super::*;

    pub struct Actor<P, L, A, B> {
        pub(super) replay_deferred: bool,
        pub(super) writer: ChannelWriter<P, L, A>,
        pub(super) deriver: UnitDeriver,
        pub(super) owed: VecDeque<Derived>,
        /// Set only where verified owed delivery is ready; every piece then needs its exact permit.
        pub(super) verified: Option<super::super::owed::OwedLog>,
        pub(super) sources: Sources<B>,
        pub(super) bindings: Arc<B>,
        /// The binding log's latest seq, watched once the channel first publishes what it owes.
        pub(super) notice: Option<watch::Receiver<u64>>,
        pub(super) waiting: Waiting,
        pub(super) clock: (tokio::time::Instant, chrono::DateTime<chrono::Utc>),
    }
}
#[cfg(not(any(test, feature = "test-support")))]
use state::Actor;
#[cfg(any(test, feature = "test-support"))]
pub use state::Actor;

#[derive(Default)]
struct Waiting {
    ready: HashMap<(UnitKey, u32), tokio::time::Instant>,
    incident: Option<String>,
}

/// Runs until stopped; `resumed` means every non-suspended source was restored.
pub async fn run_channel<P, L, A, B>(
    writer: ChannelWriter<P, L, A>,
    provider: ShadowProvider,
    bindings: Arc<B>,
    stop: watch::Receiver<bool>,
    resumed: watch::Sender<bool>,
) -> Option<StopCause>
where
    P: DiscordPort,
    L: DeliveryLease,
    A: AlarmSink,
    B: BindingEvents,
{
    let unsettled = watch::channel(None).0;
    run_projecting(writer, provider, bindings, stop, resumed, unsettled).await
}

/// [`run_channel`] publishing its [`Unsettled`] count once each poll's sources are tended.
pub async fn run_projecting<P, L, A, B>(
    writer: ChannelWriter<P, L, A>,
    provider: ShadowProvider,
    bindings: Arc<B>,
    stop: watch::Receiver<bool>,
    resumed: watch::Sender<bool>,
    unsettled: Unsettled,
) -> Option<StopCause>
where
    P: DiscordPort,
    L: DeliveryLease,
    A: AlarmSink,
    B: BindingEvents,
{
    let projections = (unsettled, Owing::default());
    run_publishing(
        writer,
        provider,
        bindings,
        (stop, resumed),
        projections,
        (None, None, false, None),
        None,
    )
    .await
}

mod cards;
mod expiry;
mod publishing;
use publishing::run_publishing;

#[cfg(any(test, feature = "test-support"))]
pub async fn run_channel_at<P, L, A, B>(
    writer: ChannelWriter<P, L, A>,
    provider: ShadowProvider,
    bindings: Arc<B>,
    stop: watch::Receiver<bool>,
    utc: chrono::DateTime<chrono::Utc>,
) -> Option<StopCause>
where
    P: DiscordPort,
    L: DeliveryLease,
    A: AlarmSink,
    B: BindingEvents,
{
    run_publishing(
        writer,
        provider,
        bindings,
        (stop, watch::channel(false).0),
        (watch::channel(None).0, Owing::default()),
        (Some(utc), None, false, None),
        None,
    )
    .await
}

pub(super) mod fresh_resume;
mod idle;
mod notice_settlement;
// Test builds open it to the notice tests mounted in the discord-layer test host.
#[cfg(not(any(test, feature = "test-support")))]
mod notice_work;
#[cfg(any(test, feature = "test-support"))]
pub mod notice_work;

pub(in crate::services::tui_o::writer) mod automatic_age;
#[cfg(test)]
#[path = "actor/codex_history.rs"]
mod codex_history;
pub mod codex_retention;
// Test seams for the actor tests mounted in the discord-layer test host.
#[cfg(any(test, feature = "test-support"))]
mod test_access;
#[cfg(any(test, feature = "test-support"))]
pub use test_access::{WAIT_LIMIT_FOR_TEST, notice_boundary_for_test};

pub mod codex_submission;

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink, B: BindingEvents> Actor<P, L, A, B> {
    fn project_operator_resumes(&mut self) {
        self.deriver.retain_owed_coords(&self.owed);
        let pieces: Vec<_> = self
            .writer
            .resume_pieces()
            .into_iter()
            .map(|(rejected, piece)| {
                (
                    rejected,
                    super::pieces::PieceWork {
                        tool_card_members: Vec::new(),
                        output_origin: self
                            .writer
                            .store()
                            .ledger()
                            .output_origin(rejected)
                            .cloned(),
                        unit_key: piece.unit_key.clone(),
                        index: piece.piece_index,
                        payload: piece.payload.clone(),
                        notice_origin: piece.notice_origin.clone(),
                        reply: self
                            .writer
                            .store()
                            .ledger()
                            .reply_to(rejected)
                            .map(super::reply_anchor::ReplyRef::Fixed),
                    },
                )
            })
            .collect();
        for (rejected_serial, piece) in pieces.into_iter().rev() {
            self.owed.retain(|item| {
                let Derived::Piece(derived) = item else {
                    return true;
                };
                if derived.unit_key != piece.unit_key || derived.index != piece.index {
                    return true;
                }
                if derived.payload != piece.payload {
                    tracing::warn!(rejected_serial, unit_key = ?piece.unit_key,
                        "[tui_o] rederived payload differs; keeping ledger payload");
                }
                false
            });
            // Retry precedes later pieces, but never a retained schema stop.
            let at = self
                .owed
                .iter()
                .rposition(|item| matches!(item, Derived::Blocked { .. }))
                .map_or(0, |blocked| blocked + 1);
            self.owed.insert(at, Derived::Piece(piece));
        }
    }

    fn utc_now(&self) -> chrono::DateTime<chrono::Utc> {
        let elapsed =
            chrono::Duration::from_std(self.clock.0.elapsed()).unwrap_or(chrono::Duration::MAX);
        self.clock
            .1
            .checked_add_signed(elapsed)
            .unwrap_or(chrono::DateTime::<chrono::Utc>::MAX_UTC)
    }

    fn observe_waiting(&mut self, restored: bool) {
        if self.writer.is_stopped() {
            return;
        }
        let now = tokio::time::Instant::now();
        let utc = self.utc_now();
        let open = self
            .writer
            .store()
            .ledger()
            .unresolved()
            .map(|(serial, piece)| {
                (
                    serial,
                    piece.unit_key.clone(),
                    piece.piece_index,
                    piece.prepared_at,
                )
            });
        let keys: HashSet<_> = self
            .owed
            .iter()
            .filter_map(|item| match item {
                Derived::Piece(piece) | Derived::Image(piece, _)
                    if !self.writer.notice_ownership_pending(piece)
                        && !open.as_ref().is_some_and(|(_, key, index, _)| {
                            key == &piece.unit_key && *index == piece.index
                        }) =>
                {
                    Some((piece.unit_key.clone(), piece.index))
                }
                _ => None,
            })
            .collect();
        self.waiting.ready.retain(|key, _| keys.contains(key));
        for key in keys {
            self.waiting.ready.entry(key).or_insert(now);
        }
        let ready = self
            .waiting
            .ready
            .values()
            .filter(|first| now - **first > WAIT_LIMIT)
            .count();
        // UTC restores a Prepared wait's initial age; monotonic elapsed advances that age thereafter.
        let prepared = open.as_ref().filter(|(_, _, _, at)| {
            utc.signed_duration_since(*at) > chrono::Duration::seconds(WAIT_LIMIT.as_secs() as i64)
        });
        if ready == 0 && prepared.is_none() {
            // A fresh actor's empty queue is evidence only after its durable sources were restored.
            let incident = self.waiting.incident.take().is_some();
            if incident
                || (restored
                    && self.waiting.ready.is_empty()
                    && open.is_none()
                    && self.writer.suspension.is_empty())
            {
                self.writer.waiting_cleared();
            }
            return;
        }
        if self.waiting.incident.is_some() {
            return;
        }
        let incident = match prepared {
            Some((serial, _, _, at)) => format!("prepared:{serial}:{}", at.to_rfc3339()),
            None => format!("ready:{}", uuid::Uuid::new_v4()),
        };
        if let Some(piece) = self
            .owed
            .iter()
            .filter_map(super::diagnostics::piece)
            .find(|piece| {
                self.waiting
                    .ready
                    .get(&(piece.unit_key.clone(), piece.index))
                    .is_some_and(|first| now - *first > WAIT_LIMIT)
            })
        {
            super::diagnostics::ready(piece, &incident, ready, prepared.map(|piece| piece.0));
        }
        self.waiting.incident = Some(incident.clone());
        self.writer.alarm(WriterAlarm::WaitingTooLong {
            incident,
            ready,
            prepared: prepared.map(|piece| piece.0),
        });
    }

    fn delivery_allowed(&mut self) -> bool {
        let owing = !self.owed.is_empty() || self.writer.has_local_retry();
        self.writer.delivery_allowed(owing)
    }

    fn refilter_after_open(&mut self) -> bool {
        let summary = if let Some(log) = &mut self.verified {
            log.refilter_after_open(self.writer.store().ledger())
        } else if super::replay::after_open(&mut self.replay_deferred, self.writer.store().ledger())
        {
            Some(self.owed.finish_replay(self.writer.store().ledger()))
        } else {
            None
        };
        if let Some(summary) = summary {
            self.deriver.retain_owed_coords(&self.owed);
            self.writer.boot.replay("refilter", 0, summary, 0);
            return true;
        }
        false
    }

    /// Verified sources are restored apart from delivery permission, which each piece proves.
    fn sources_allowed(&mut self) -> bool {
        if self.verified.is_none() {
            return self.delivery_allowed();
        }
        let channel = self.writer.channel();
        let suspension = self.writer.suspension.clone();
        self.writer
            .store()
            .cursors()
            .filter(|cursor| !cursor.retired && !suspension.contains(&cursor.source))
            .all(|cursor| {
                crate::services::tui_prompt_dedupe::codex_verified_o_source_allowed(
                    channel,
                    &cursor.source,
                )
            })
    }

    /// Delivers in order and publishes the position after each piece, so a long drain shows its
    /// progress to health while it runs.
    async fn deliver_owed(&mut self, progress: &super::progress::Publisher, first_drain: bool) {
        use super::diagnostics;
        use tracing::Instrument as _;
        if let Some(log) = &mut self.verified {
            if first_drain {
                for piece in self.owed.iter().filter_map(diagnostics::piece) {
                    diagnostics::drain_piece(piece, "verified_queue", None);
                }
            }
            let (legacy, unsealed) = (self.owed.len(), self.deriver.has_unsealed());
            let delivered = |writer: &mut ChannelWriter<P, L, A>, log: &super::owed::OwedLog| {
                let (retry, owed) = (writer.has_local_retry(), legacy + log.work.len());
                let notice_pending = writer.notice_pending_progress();
                let ledger = writer.store().ledger();
                progress.publish(super::progress::position(
                    owed,
                    retry,
                    ledger,
                    unsealed,
                    notice_pending,
                ));
            };
            // Legacy retries in `owed` have no provenance, so they stay Unknown here.
            let (deriver, sources) = (&mut self.deriver, &mut self.sources);
            let scope = move |source: &crate::services::tui_o::shadow::SourceId| {
                deriver
                    .ready_to_certify(source)
                    .then(|| sources.replay_scope(source, deriver.replay_projection(), None))
                    .flatten()
            };
            return super::owed::deliver_owed(&mut self.writer, log, scope, delivered).await;
        }
        let mut budget = super::replay::Budget::new();
        let undecided = |item: &Derived| {
            let piece = diagnostics::piece(item);
            piece.is_some_and(|piece| self.writer.undecided.contains(&piece.unit_key))
        };
        self.owed.make_contiguous().sort_by_key(undecided);
        let visits = self.owed.partition_point(|item| !undecided(item));
        for _ in 0..visits {
            let refusal = if self.writer.stopping() {
                Some("writer_stopping")
            } else if !self.delivery_allowed() {
                Some("source_delivery_denied")
            } else {
                None
            };
            if let Some(branch) = refusal {
                if first_drain {
                    for piece in self.owed.iter().filter_map(diagnostics::piece) {
                        diagnostics::drain_piece(piece, branch, None);
                    }
                }
                return;
            }
            let Some(item) = self.owed.front() else {
                return;
            };
            if !self.writer.notice_delivery_ready(item) {
                if first_drain {
                    diagnostics::drain(item, "notice_delivery_not_ready", None);
                }
                self.owed.rotate_left(1);
                continue;
            }
            let input = matches!(item, Derived::Piece(piece) if piece.unit_key.kind == crate::services::tui_o::shadow::UnitKind::InputNotice);
            let mut settled = self.deriver.owed_coord(item);
            if let Some(coord) = &mut settled
                && self.owed.len()
                    <= crate::services::tui_o::store::ledger::settlement::MAX_HOLES + 1
                && self.deriver.ready_to_certify(&coord.source)
                && let Some(scope) = self.sources.replay_scope(
                    &coord.source,
                    self.deriver.replay_projection(),
                    Some(self.writer.store()),
                )
                && self
                    .writer
                    .store()
                    .ledger()
                    .input_notices()
                    .unresolved
                    .is_empty()
            {
                let holes: Option<Vec<_>> = self
                    .owed
                    .iter()
                    .skip(1)
                    .map(|pending| {
                        let at = self.deriver.owed_coord(pending)?;
                        (at.source != coord.source || super::replay::independent_hole(pending))
                            .then_some(at)
                    })
                    .collect();
                if let Some(holes) = holes {
                    let ranges: Vec<_> = holes
                        .into_iter()
                        .filter_map(|hole| (hole.source == coord.source).then_some(hole.range))
                        .collect();
                    if let Err(error) = self
                        .writer
                        .store()
                        .certify_settlement(coord, scope, &ranges)
                    {
                        self.writer.stop(WriterAlarm::Halted {
                            detail: format!("settled replay: {error:?}"),
                        });
                        return;
                    }
                }
            }
            let step = if first_drain {
                let step = self
                    .writer
                    .deliver_admitted(item, None, settled)
                    .instrument(tracing::info_span!("tui_o_first_drain"))
                    .await;
                if step != Step::Done {
                    diagnostics::drain(item, "deliver", Some(step));
                }
                step
            } else {
                self.writer.deliver_admitted(item, None, settled).await
            };
            if step != Step::Done && !(input && step == Step::Withheld) {
                return;
            }
            let acked = if input {
                super::owed::acked(self.writer.store().ledger(), item)
            } else {
                !self.writer.has_local_retry()
            };
            if acked {
                self.writer.boot.drained();
            }
            if self.refilter_after_open() {
                return;
            }
            if acked {
                if let Some(item) = self.owed.pop_front() {
                    self.deriver.forget_owed_coord(&item);
                }
            } else if input {
                self.owed.rotate_left(1);
            }
            progress.publish(self.progress());
            if self.writer.has_local_retry() {
                return;
            }
            budget.yield_if_due().await;
        }
    }

    fn collect_settled(&mut self, now: std::time::SystemTime, archive_ready: bool) {
        if !self.delivery_allowed() {
            return;
        }
        let open = self.writer.store().ledger().unresolved().is_some();
        if self.writer.is_stopped()
            || self.replay_deferred
            || self.writer.has_local_retry()
            || open
            || !self.owed.is_empty()
            || !self.notice_raw_independent()
            || self.deriver.tool_card_debt() > 0
        {
            return;
        }
        let protected = self.verified.as_ref().map(super::owed::protected);
        let collectable =
            self.sources
                .collectable(&self.deriver, self.writer.store(), now, archive_ready);
        let mut freed = false;
        for (source, mut keep, scope) in collectable {
            if self.deriver.upload_input_source() == Some(&source)
                || protected
                    .as_ref()
                    .is_some_and(|keys| keys.contains(&source_key(&source)))
                || self.writer.store().pending_spool_notice(&source)
                || !crate::services::tui_prompt_dedupe::codex_verified_o_source_allowed(
                    self.writer.channel(),
                    &source,
                )
            {
                continue;
            }
            let _publication = match self.writer.store().spool_collection_guard(&source) {
                Ok(Some(guard)) => guard,
                Ok(None) => continue,
                Err(error) if error.would_block() => {
                    self.sources.retry_spool_retention(now + POLL_INTERVAL);
                    continue;
                }
                Err(error) => {
                    self.writer.stop(WriterAlarm::Halted {
                        detail: format!("spool retention: {error:?}"),
                    });
                    return;
                }
            };
            let mut archive = false;
            if let Some(scope) = scope
                && self.sources.retention_caught_up()
            {
                match self
                    .writer
                    .store()
                    .certify_spool_collection(&source, scope, now)
                {
                    Ok(true) => {
                        keep = 0;
                        archive = true;
                    }
                    Ok(false) => {}
                    Err(error) => {
                        self.writer.stop(WriterAlarm::Halted {
                            detail: format!("spool retention: {error:?}"),
                        });
                        return;
                    }
                }
            }
            while self.writer.store().retained_segments(&source) > keep
                && (!archive || self.sources.retention_caught_up())
                && self.writer.store().settled_replay_allows_gc(&source)
            {
                if let Err(error) = self.writer.store().gc_oldest_segment(&source) {
                    let violation = self.writer.store().ledger().violation().map(str::to_string);
                    let alarm = match violation {
                        Some(detail) => WriterAlarm::LedgerViolation { detail },
                        None => WriterAlarm::Halted {
                            detail: format!("spool gc: {error:?}"),
                        },
                    };
                    self.writer.stop(alarm);
                    return;
                }
                freed = true;
            }
        }
        if !freed && let Some(source) = self.sources.stalled(&self.deriver) {
            self.writer.stop(WriterAlarm::RotationStalled { source });
        }
    }

    /// Sources rotated away from whose cursor is not retired yet: O still reads each of them.
    fn unsettled(&mut self) -> Option<usize> {
        self.unsettled_with_cache(&mut UnsettledCache::default())
    }

    fn unsettled_with_cache(&mut self, cache: &mut UnsettledCache) -> Option<usize> {
        self.writer.store().unsettled_rotation(cache).ok()
    }

    /// What this poll left owed, whether a unit waits on its seal, and the ledger position.
    fn progress(&mut self) -> super::progress::ChannelProgress {
        let verified = self.verified.as_ref().map_or(0, |log| log.work.len());
        let (retry, unsealed) = (self.writer.has_local_retry(), self.deriver.has_unsealed());
        let owed =
            self.owed.len() + verified + self.notice_debt_open() + self.deriver.tool_card_debt();
        let notice_pending = self.writer.notice_pending_progress();
        let ledger = self.writer.store().ledger();
        super::progress::position(owed, retry, ledger, unsealed, notice_pending)
    }

    /// Pieces, an open `Prepared`, unsealed units, sources read short of their end, binds not
    /// applied, verified work, POSTs in flight and each source's capture, stamped `asked`; `None` when the store, checkpoint or a source length is unreadable.
    fn undelivered(&mut self, asked: u64) -> Option<Undelivered> {
        let channel = self.writer.channel();
        let notice = (self.notice).get_or_insert_with(|| self.bindings.subscribe(channel));
        let latest = *notice.borrow();
        let notice_extra = self.notice_debt_extra();
        let notice_owed = notice_extra
            + self
                .owed
                .iter()
                .filter(|item| {
                    matches!(item, Derived::Piece(piece)
                    if piece.unit_key.kind == crate::services::tui_o::shadow::UnitKind::InputNotice)
                })
                .count();
        let (owed, unsealed) = (
            self.owed.len()
                + usize::from(self.writer.has_local_retry())
                + notice_extra
                + self.deriver.tool_card_debt(),
            usize::from(self.deriver.has_unsealed()),
        );
        let store = self.writer.store();
        let prepared = usize::from(store.ledger().unresolved().is_some());
        let (rotation, checkpoint, _) = store.binding_snapshot().ok()?;
        let mut uncaptured = self.sources.unattached_children(store)?;
        let mut torn_tails = Vec::new();
        let mut captured = Vec::new();
        for cursor in store
            .cursors()
            .filter(|cursor| !cursor.retired && !self.sources.is_parked(&cursor.source))
        {
            let len = std::fs::metadata(&cursor.source.path).ok()?.len();
            if cursor.captured_through < len {
                uncaptured += 1;
                if self
                    .sources
                    .torn_tail(&cursor.source, cursor.captured_through, len)
                {
                    torn_tails.push(cursor.source.clone());
                }
            }
            captured.push((
                cursor.source.path.clone(),
                (cursor.source.dev, cursor.source.ino),
                cursor.captured_through,
            ));
        }
        let unapplied = latest.saturating_sub(checkpoint.unwrap_or(0));
        let unapplied = usize::try_from(unapplied).unwrap_or(usize::MAX);
        let links = rotation.links.values();
        let waiting = links.filter(|link| {
            matches!(link.boundary, Boundary::Pending { .. })
                || self
                    .sources
                    .retired_lineage_pending(store, &source_key(&link.source))
        });
        Some(Undelivered {
            owed,
            notice_owed,
            prepared,
            unsealed,
            uncaptured,
            torn_tails,
            binding_pending: unapplied.saturating_add(waiting.count()),
            asked,
            verified_work: self.verified.as_ref().map_or(0, |log| log.work.len()),
            // A channel no writer counted yet has started no POST in this process.
            posting: self.writer.posts_in_flight().unwrap_or(0),
            captured,
        })
    }

    /// Applies new binds first, so a bound source is read in the same poll as its predecessor.
    fn read_sources(&mut self) -> Vec<UnitKey> {
        if !super::restart_end::capture_current(
            &mut self.deriver,
            self.writer.channel(),
            self.bindings.as_ref(),
        ) {
            return Vec::new();
        }
        if self.writer.is_stopped() || !self.sources_allowed() {
            return Vec::new();
        }
        let (writer, deriver) = (&mut self.writer, &mut self.deriver);
        let read = (self.sources.follow(writer))
            .and_then(|()| match &mut self.verified {
                Some(log) => self.sources.capture(writer, deriver, log),
                None => self.sources.capture(writer, deriver, &mut self.owed),
            })
            .and_then(|()| self.sources.tend(writer));
        if let Err(alarm) = read {
            self.writer.stop(alarm);
        }
        self.persist_notice_evidence()
    }
}

#[cfg(all(test, unix))]
#[path = "p5a2_actor_tests.rs"]
pub(crate) mod p5a2_tests;
