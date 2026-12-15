//! Held native jobs retry when their inputs change or a transient failure backoff expires.
use super::*;
use crate::logging::observation::{Change, record};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::tui_input::human_frame::history::v2::native::{Disposition, ReceiptDecision};
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::shadow::capture::Fingerprint;
use crate::services::tui_o::store::spool::source_key;
use crate::services::tui_o::writer::actor::native_input::ReceiptHold;
use std::path::{Path, PathBuf};
use std::task::Poll;
use std::time::Duration;
use tokio::time::Instant;

#[derive(Default)]
struct ChannelRetry {
    db_failures: u64,
    epoch: u64,
    primary_hold: Option<(LedgerKey, String)>,
    follower_hold: Option<String>,
}

static RETRIES: std::sync::LazyLock<dashmap::DashMap<u64, ChannelRetry>> =
    std::sync::LazyLock::new(Default::default);

const FIRST_WAIT: Duration = Duration::from_secs(1);
const LONGEST_WAIT: Duration = Duration::from_secs(60);
const LIVE_RETRY: Duration = Duration::from_millis(500);

/// Called where a channel's outbox write or terminal receipt commit fails.
pub(in crate::services::discord::turn_finalizer) fn note_db_failure(channel: u64) {
    RETRIES.entry(channel).or_default().db_failures += 1;
}

/// Read before a try, then handed to [`Seen::record`] with its result.
pub(super) fn db_failures(channel: u64) -> u64 {
    RETRIES.get(&channel).map_or(0, |retry| retry.db_failures)
}

fn retry_epoch(channel: u64) -> u64 {
    RETRIES.get(&channel).map_or(0, |retry| retry.epoch)
}

fn file_stamp(path: &std::path::Path) -> Result<Option<Fingerprint>, String> {
    match std::fs::metadata(path) {
        Ok(meta) => Fingerprint::of(&meta).map(Some).map_err(|e| e.to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

fn row_stamp(channel: u64) -> Result<Option<Fingerprint>, String> {
    use crate::services::discord::inflight::{inflight_runtime_root, inflight_state_path};
    inflight_runtime_root().map_or(Ok(None), |root| {
        file_stamp(&inflight_state_path(&root, &ProviderKind::Claude, channel))
    })
}

#[derive(PartialEq)]
struct WorkStamp {
    retry_epoch: u64,
    registry: u64,
    generation: u64,
    files: [Option<Fingerprint>; 2],
    pg_ready: Option<bool>,
}

#[derive(Default)]
pub(super) struct WorkState {
    registry: Option<(u64, Option<Fingerprint>, u64)>,
    stamp: Option<WorkStamp>,
    revision: u64,
}

impl Port {
    pub(super) fn sample_work(
        &self,
        binding_path: impl FnOnce() -> std::io::Result<Option<PathBuf>>,
    ) -> Poll<Option<u64>> {
        let Some(registry) = &self.registry else {
            return Poll::Ready(None);
        };
        let mut work = match self.work_seen.try_lock() {
            Ok(work) => work,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Poll::Pending,
        };
        let revision = match registry
            .try_native_classification_revision_since(self.channel, &mut work.registry)
        {
            Ok(Some(revision)) => revision,
            Ok(None) => return Poll::Pending,
            Err(_) => return Poll::Ready(None),
        };
        let Some(stamp) = binding_path()
            .ok()
            .and_then(|path| self.work_files(revision, path.as_deref()))
        else {
            return Poll::Ready(None);
        };
        if work.stamp.as_ref() != Some(&stamp) {
            let Some(revision) = work.revision.checked_add(1) else {
                return Poll::Ready(None);
            };
            work.stamp = Some(stamp);
            work.revision = revision;
        }
        Poll::Ready(Some(work.revision))
    }

    fn work_files(&self, registry: u64, log: Option<&Path>) -> Option<WorkStamp> {
        let files = [
            row_stamp(self.channel).ok()?,
            log.map_or(Ok(None), file_stamp).ok()?,
        ];
        let waiting = self
            .retry_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        let pool = waiting.then(|| self.shared.pg_pool.as_ref()).flatten();
        Some(WorkStamp {
            retry_epoch: retry_epoch(self.channel),
            registry,
            generation: self.shared.restart.current_generation,
            files,
            pg_ready: pool.map(|pool| {
                pool.num_idle() > 0 || pool.size() < pool.options().get_max_connections()
            }),
        })
    }
}

impl TurnFinalizer {
    pub(in crate::services::discord::turn_finalizer) fn reoffer_native(channel: u64) {
        RETRIES.entry(channel).or_default().epoch += 1;
        crate::services::tui_o::store::wake_writer(channel);
    }

    pub(in crate::services::discord::turn_finalizer) fn native_hold_reason(
        key: LedgerKey,
    ) -> String {
        let retry = RETRIES.get(&key.channel_id.get());
        retry
            .as_ref()
            .and_then(|retry| retry.primary_hold.as_ref())
            .filter(|(owner, _)| *owner == key)
            .map_or_else(
                || "waiting for native offer or cleanup".into(),
                |(_, reason)| reason.clone(),
            )
    }
}

fn note_hold(channel: u64, key: Option<LedgerKey>, reason: &str) {
    let change = {
        let mut retry = RETRIES.entry(channel).or_default();
        match key {
            Some(key) => record(&mut retry.primary_hold, (key, reason.into())),
            None => record(&mut retry.follower_hold, reason.into()),
        }
    };
    if change != Change::Repeated {
        tracing::info!(
            channel_id = channel,
            ?key,
            reason,
            "native settlement pending"
        );
    }
}

/// An `Arc` compared by identity. Holding it keeps its address from being reused.
#[derive(Clone)]
struct Same(Arc<CancelToken>);
impl PartialEq for Same {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

pub(super) struct Offered(
    pub(super) Observation,
    pub(super) Observation,
    pub(super) usize,
    pub(super) NoticeOrigin,
);

impl PartialEq for Offered {
    fn eq(&self, other: &Self) -> bool {
        fn agrees(a: &Observation, b: &Observation) -> bool {
            let Observation {
                binding,
                generation,
                binding_seq,
                revision: _,
                through,
                registrations_fingerprint,
                devices,
                terminal,
                evidence,
                receipts,
            } = a;
            binding == &b.binding
                && *generation == b.generation
                && *binding_seq == b.binding_seq
                && *through == b.through
                && registrations_fingerprint == &b.registrations_fingerprint
                && devices == &b.devices
                && terminal == &b.terminal
                && evidence == &b.evidence
                && receipts == &b.receipts
        }
        self.2 == other.2
            && self.3 == other.3
            && agrees(&self.0, &other.0)
            && agrees(&self.1, &other.1)
    }
}

/// What every job of one poll read alike.
#[derive(PartialEq)]
struct State {
    epoch: u64,
    registries: Vec<u64>,
    custody: Vec<(String, u64, Option<Same>)>,
    pending: Vec<String>,
    owner: Option<(Option<u64>, Option<String>, Option<Same>)>,
    row: Option<Fingerprint>,
}

/// What a job was last tried against. A registry write, custody change, newly held job, turn
/// owner change, inflight row write or pool change makes it differ. A new port starts empty.
#[derive(Clone)]
pub(super) struct Stamp {
    state: Arc<State>,
    pool: Option<bool>,
    offer: Option<Arc<Offered>>,
    /// An executed live job and its owning turn if it releases the mailbox.
    executed_live: Option<Option<LedgerKey>>,
}

impl Stamp {
    pub(super) fn with_offer(mut self, offer: Offered) -> Self {
        self.offer = Some(Arc::new(offer));
        self
    }
}

/// One job's last try: what differed per job, and the backoff of a transient failure.
enum Tried {
    Settlement {
        pool: Option<bool>,
        offer: Option<Arc<Offered>>,
        backoff: Option<(Instant, Duration)>,
        has_work: bool,
    },
    Receipt(Arc<ReceiptHold>),
}

/// The shared state is kept once, so each try compares it once rather than per entry.
#[derive(Default)]
struct Memo {
    state: Option<Arc<State>>,
    tried: HashMap<String, Tried>,
}

impl Memo {
    /// Whether `state` is the kept one; an equal copy replaces it so later checks are pointer
    /// checks.
    fn same_state(&mut self, state: &Arc<State>) -> bool {
        match &self.state {
            Some(kept) if Arc::ptr_eq(kept, state) => true,
            Some(kept) if **kept == **state => {
                self.state = Some(state.clone());
                true
            }
            _ => false,
        }
    }
}

#[derive(Default)]
pub(super) struct Seen(Mutex<Memo>);

impl Seen {
    pub(super) fn receipt_probe(&self, source: &SourceId) -> Option<Arc<ReceiptHold>> {
        let memo = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match memo.tried.get(&source_key(source)) {
            Some(Tried::Receipt(receipt)) if receipt.origin.record.source == *source => {
                Some(receipt.clone())
            }
            _ => None,
        }
    }

    pub(super) fn record_receipt(
        &self,
        observed: Observation,
        origin: NoticeOrigin,
        decision: ReceiptDecision,
        (live, boot): &Custody,
    ) {
        let Some(receipt) = observed.receipts.into_iter().next() else {
            return;
        };
        let id = source_key(&origin.record.source);
        let mut memo = self.0.lock().unwrap_or_else(|e| e.into_inner());
        memo.tried.retain(|_, t| match t {
            Tried::Receipt(r) => {
                let (ns, ticket) = r.receipt.identity();
                live.iter()
                    .any(|p| p.namespace == ns && p.ticket.key == ticket.key)
                    || boot.iter().any(|p| {
                        let (owner, key) = p.identity();
                        owner == ns && key.key == ticket.key
                    })
            }
            _ => true,
        });
        memo.tried.insert(
            id,
            Tried::Receipt(Arc::new(ReceiptHold {
                decision,
                receipt,
                origin,
                generation: observed.generation,
                devices: observed.devices,
                fingerprint: observed.registrations_fingerprint,
            })),
        );
    }

    pub(super) fn forget(&self, id: &str) {
        let mut memo = self.0.lock().unwrap_or_else(|e| e.into_inner());
        memo.tried.remove(id);
    }

    /// True while `id` was last tried against this same stamp and any backoff is still running.
    pub(super) fn holds(&self, id: &str, stamp: &Stamp, offered: Option<&Offered>) -> bool {
        self.held(id, stamp, offered).is_some()
    }

    fn held(
        &self,
        id: &str,
        stamp: &Stamp,
        offered: Option<&Offered>,
    ) -> Option<(bool, Option<Instant>)> {
        let mut memo = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !memo.same_state(&stamp.state) {
            return None;
        }
        match memo.tried.get(id) {
            Some(Tried::Settlement {
                pool,
                offer,
                backoff,
                has_work,
            }) if *pool == stamp.pool
                && offer.as_deref() == offered
                && backoff.is_none_or(|(at, wait)| at.elapsed() < wait) =>
            {
                Some((*has_work, backoff.map(|(at, wait)| at + wait)))
            }
            _ => None,
        }
    }

    /// Finish and unconfirmed publication clear the memo entry. Other held jobs wait for a stamp
    /// change, with a backoff for database failure and registry contention.
    pub(super) fn record(
        &self,
        (id, channel): (String, u64),
        stamp: Stamp,
        result: &Result<bool, String>,
        failures: u64,
        has_work: bool,
    ) -> Option<Instant> {
        let mut memo = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !memo.same_state(&stamp.state) {
            memo.tried
                .retain(|_, tried| matches!(tried, Tried::Receipt(_)));
            memo.state = Some(stamp.state.clone());
        }
        // Recheck the flush on the next poll. Its success leaves the classification unchanged.
        if result == &Ok(true)
            || result
                .as_ref()
                .is_err_and(|error| Registry::is_native_publication_unconfirmed(error))
        {
            memo.tried.remove(&id);
            return None;
        }
        let database_failed = db_failures(channel) != failures;
        let registry_busy = result
            .as_ref()
            .is_err_and(|e| Registry::is_native_control_busy(e));
        if let (Some(Offered(observed, _, index, _)), Err(error)) = (stamp.offer.as_deref(), result)
            && let Some(owner) = &observed.evidence[*index].ticket.owning_episode
        {
            let key = TurnKey::new(
                ChannelId::new(channel),
                owner.user_message_id,
                owner.generation,
            )
            .with_episode_nonce(Some(&owner.turn_nonce));
            note_hold(channel, Some(key.exact_key()), error);
        }
        let backoff = if stamp.executed_live.is_some()
            && !database_failed
            && (registry_busy || result == &Ok(false))
        {
            Some((Instant::now(), LIVE_RETRY))
        } else {
            (database_failed || registry_busy).then(|| {
                let wait = match memo.tried.get(&id) {
                    Some(Tried::Settlement {
                        pool,
                        offer,
                        backoff,
                        ..
                    }) if *pool == stamp.pool && offer.as_deref() == stamp.offer.as_deref() => {
                        backoff.map_or(FIRST_WAIT, |(_, wait)| wait * 2)
                    }
                    _ => FIRST_WAIT,
                };
                (Instant::now(), wait.min(LONGEST_WAIT))
            })
        };
        let (pool, offer) = (stamp.pool, stamp.offer);
        memo.tried.insert(
            id,
            Tried::Settlement {
                pool,
                offer,
                backoff,
                has_work,
            },
        );
        backoff.map(|(at, wait)| at + wait)
    }
}

fn retry_at(next: &mut Option<Instant>, at: Instant) {
    *next = Some(next.map_or(at, |current| current.min(at)));
}

impl Port {
    pub(super) async fn retry_held(&self) {
        let next = self.retry_jobs().await;
        *self.retry_at.lock().unwrap_or_else(|e| e.into_inner()) = next;
    }

    async fn retry_jobs(&self) -> Option<Instant> {
        self.retry_source_bindings().await;
        let soon = Instant::now() + crate::services::tui_o::writer::actor::POLL_INTERVAL;
        let custody = self.custody().await;
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        if pending.is_empty()
            && custody
                .as_ref()
                .is_ok_and(|(live, boot)| live.is_empty() && boot.is_empty())
        {
            return None;
        }
        let stamp = match &custody {
            Ok(custody) => self.stamp(custody).await.ok(),
            Err(_) => None,
        };
        let mut next = stamp.is_none().then_some(soon);
        let held = |id: &str, next: &mut Option<Instant>| {
            stamp
                .as_ref()
                .and_then(|s| self.retried.held(id, s, None))
                .is_some_and(|(active, deadline)| {
                    if active {
                        retry_at(next, deadline.unwrap_or(soon));
                    }
                    true
                })
        };
        let ready = pending
            .into_iter()
            .filter(|id| !held(id, &mut next))
            .collect::<Vec<_>>();
        // `None` is custody with nothing to submit, remembered so it is not read again.
        let mut jobs: HashMap<_, _> = {
            let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            ready
                .into_iter()
                .filter_map(|id| pending.get(&id).cloned().map(|job| (id, Some(job))))
                .collect()
        };
        if let Ok((live, boot)) = custody {
            let cold = |ticket: &Ticket| ticket.key["attempt"]["source"]["kind"] == "pre_source";
            if live.iter().any(|input| cold(&input.ticket))
                || boot
                    .iter()
                    .any(|input| !input.settled && cold(input.identity().1))
            {
                retry_at(&mut next, soon);
            }
            for input in live {
                let Ok(id) = input_id(&input.namespace, &input.ticket) else {
                    retry_at(&mut next, soon);
                    continue;
                };
                if held(&id, &mut next) {
                    continue;
                }
                match self.saved_live(&input) {
                    Ok(Some(job)) => {
                        jobs.insert(id, Some(job));
                    }
                    Ok(None) => {
                        jobs.entry(id).or_insert(None);
                    }
                    Err(_) => retry_at(&mut next, soon),
                }
            }
            if !boot.is_empty() {
                match Registry::runtime() {
                    Ok(history) => {
                        for input in boot {
                            let (ns, t) = input.identity();
                            let Ok(id) = input_id(ns, t) else {
                                retry_at(&mut next, soon);
                                continue;
                            };
                            if held(&id, &mut next) {
                                continue;
                            }
                            let Ok(input) = input.refreshed(&history) else {
                                retry_at(&mut next, soon);
                                continue;
                            };
                            let (ns, t) = input.identity();
                            match history.native_settlement(ns, t) {
                                Ok(saved) if saved.outcome.is_some() && !saved.cleanup_complete => {
                                    let job = Job::Boot(Box::new(input), history.clone(), None);
                                    jobs.insert(id, Some(job));
                                }
                                Ok(_) => {
                                    jobs.entry(id).or_insert(None);
                                }
                                Err(_) => retry_at(&mut next, soon),
                            }
                        }
                    }
                    Err(_) => retry_at(&mut next, soon),
                }
            }
        }
        for (id, job) in jobs {
            let failures = db_failures(self.channel);
            let has_work = job.is_some();
            let executed = match &job {
                Some(Job::Live(work, _))
                    if work.admission.evidence.disposition == Disposition::Executed =>
                {
                    Some(work.primary_key().map(|key| key.exact_key()))
                }
                _ => None,
            };
            let result = match job {
                Some(job) => self.submit(&id, job).await,
                None => Ok(false),
            };
            if let Err(error) = &result {
                tracing::debug!(channel_id = self.channel, %error, "native acknowledgement remains pending");
            }
            if let Some(key) = executed
                && result != Ok(true)
            {
                let reason = result
                    .as_ref()
                    .err()
                    .map_or("native cleanup deferred", String::as_str);
                note_hold(self.channel, key, reason);
            }
            let deadline = if let Some(stamp) = &stamp {
                let mut stamp = stamp.clone();
                stamp.executed_live = executed;
                self.retried
                    .record((id, self.channel), stamp, &result, failures, has_work)
            } else {
                self.retried.forget(&id);
                None
            };
            if has_work && result != Ok(true) {
                retry_at(&mut next, deadline.unwrap_or(soon));
            }
        }
        next
    }

    /// Read before the job runs, so a change made during the try is seen as a change.
    pub(super) async fn stamp(&self, (live, boot): &Custody) -> Result<Stamp, String> {
        let epoch = retry_epoch(self.channel);
        let mut registries = Vec::new();
        for history in registries_of(live, !boot.is_empty())?.0 {
            registries.push(history.native_classification_revision_for_channel(self.channel)?);
        }
        let mut custody = Vec::new();
        for input in live {
            let id = input_id(&input.namespace, &input.ticket)?;
            custody.push((id, input.key.generation, input.actor.clone().map(Same)));
        }
        for input in boot {
            let (namespace, ticket) = input.identity();
            custody.push((input_id(namespace, ticket)?, 0, None));
        }
        let mut pending: Vec<_> = (self.pending.lock().unwrap_or_else(|e| e.into_inner()))
            .keys()
            .cloned()
            .collect();
        pending.sort();
        let owner = match self.shared.mailbox_peek(ChannelId::new(self.channel)) {
            Some(mailbox) => {
                let slot = mailbox.snapshot().await;
                let actor = slot.cancel_token.map(Same);
                let message = slot.active_user_message_id.map(|m| m.get());
                Some((message, slot.active_turn_nonce, actor))
            }
            None => None,
        };
        let row = row_stamp(self.channel)?;
        // A connection could be taken without waiting.
        let pool = (self.shared.pg_pool.as_ref())
            .map(|pool| pool.num_idle() > 0 || pool.size() < pool.options().get_max_connections());
        let state = State {
            epoch,
            registries,
            custody,
            pending,
            owner,
            row,
        };
        Ok(Stamp {
            state: Arc::new(state),
            pool,
            executed_live: None,
            offer: None,
        })
    }
}

/// Each registry the custody names once; boot custody lives in the runtime registry.
pub(super) fn registries_of(
    live: &[Arc<NativePrepared>],
    boot: bool,
) -> Result<(Vec<Registry>, Option<Registry>), String> {
    let mut histories: Vec<Registry> = Vec::new();
    for input in live {
        if !histories
            .iter()
            .any(|history| history.same_control_registry(&input.history))
        {
            histories.push(input.history.clone());
        }
    }
    let boot = boot.then(Registry::runtime).transpose()?;
    if let Some(history) = &boot
        && !histories.iter().any(|h| h.same_control_registry(history))
    {
        histories.push(history.clone());
    }
    Ok((histories, boot))
}
