//! Held native jobs retry when their inputs change or a transient failure backoff expires.
use super::*;
use crate::logging::observation::{Change, record};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::tui_input::human_frame::history::v2::native::{Disposition, ReceiptRevision};
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::shadow::capture::Fingerprint;
use crate::services::tui_o::store::spool::source_key;
use crate::services::tui_o::writer::input_facts::native::MembershipReceipt;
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

type Offered = (Observation, Observation, usize, NoticeOrigin);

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
    offer: Option<Offered>,
    /// An executed live job and its owning turn if it releases the mailbox.
    executed_live: Option<Option<LedgerKey>>,
}

/// One job's last try: what differed per job, and the backoff of a transient failure.
enum Tried {
    Settlement {
        pool: Option<bool>,
        offer: Option<Box<Offered>>,
        backoff: Option<(Instant, Duration)>,
    },
    Receipt {
        revision: ReceiptRevision,
        receipt: Box<MembershipReceipt>,
        source: SourceId,
        binding_seq: u64,
        logical_session: String,
        execution_nonce: String,
        generation: u64,
        devices: Vec<u64>,
        fingerprint: String,
    },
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
    pub(super) fn holds_receipt(
        &self,
        observed: &Observation,
        origin: &NoticeOrigin,
        (channels, controls): (&[u64], &[u64]),
    ) -> bool {
        let current = |revision: &ReceiptRevision| match revision {
            ReceiptRevision::Channel(r) => channels.contains(r),
            ReceiptRevision::Control(r) => controls.contains(r),
        };
        let id = source_key(&origin.record.source);
        let mut memo = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(Tried::Receipt {
            revision,
            receipt,
            source,
            binding_seq,
            logical_session,
            execution_nonce,
            generation,
            devices,
            fingerprint,
        }) = memo.tried.get(&id)
            && current(revision)
            && *source == origin.record.source
            && *binding_seq == origin.binding_seq
            && *logical_session == origin.logical_session
            && *execution_nonce == origin.execution_nonce
            && *generation == observed.generation
            && *devices == observed.devices
            && *fingerprint == observed.registrations_fingerprint
            && Some(receipt.as_ref()) == observed.receipts.first()
        {
            return true;
        }
        memo.tried.retain(
            |_, tried| !matches!(tried, Tried::Receipt {revision, ..} if !current(revision)),
        );
        false
    }

    pub(super) fn record_receipt(
        &self,
        observed: Observation,
        origin: NoticeOrigin,
        revision: ReceiptRevision,
    ) {
        let Some(receipt) = observed.receipts.into_iter().next() else {
            return;
        };
        let id = source_key(&origin.record.source);
        let mut memo = self.0.lock().unwrap_or_else(|e| e.into_inner());
        memo.tried.insert(
            id,
            Tried::Receipt {
                revision,
                receipt: Box::new(receipt),
                source: origin.record.source,
                binding_seq: origin.binding_seq,
                logical_session: origin.logical_session,
                execution_nonce: origin.execution_nonce,
                generation: observed.generation,
                devices: observed.devices,
                fingerprint: observed.registrations_fingerprint,
            },
        );
    }

    pub(super) fn forget(&self, id: &str) {
        let mut memo = self.0.lock().unwrap_or_else(|e| e.into_inner());
        memo.tried.remove(id);
    }

    /// True while `id` was last tried against this same stamp and any backoff is still running.
    pub(super) fn holds(&self, id: &str, stamp: &Stamp) -> bool {
        let mut memo = self.0.lock().unwrap_or_else(|e| e.into_inner());
        memo.same_state(&stamp.state)
            && matches!(memo.tried.get(id), Some(Tried::Settlement { pool, offer, backoff })
                if *pool == stamp.pool && offer.as_deref() == stamp.offer.as_ref()
                    && backoff.is_none_or(|(at, wait)| at.elapsed() < wait))
    }

    /// Finish and unconfirmed publication clear the memo entry. Other held jobs wait for a stamp
    /// change, with a backoff for database failure and registry contention.
    pub(super) fn record(
        &self,
        (id, channel): (String, u64),
        stamp: Stamp,
        result: &Result<bool, String>,
        failures: u64,
    ) {
        let mut memo = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !memo.same_state(&stamp.state) {
            memo.tried
                .retain(|_, tried| matches!(tried, Tried::Receipt { .. }));
            memo.state = Some(stamp.state.clone());
        }
        // Recheck the flush on the next poll. Its success leaves the classification unchanged.
        if result == &Ok(true)
            || result
                .as_ref()
                .is_err_and(|error| Registry::is_native_publication_unconfirmed(error))
        {
            memo.tried.remove(&id);
            return;
        }
        let database_failed = db_failures(channel) != failures;
        let registry_busy = result
            .as_ref()
            .is_err_and(|e| Registry::is_native_control_busy(e));
        if let (Some((observed, _, index, _)), Err(error)) = (&stamp.offer, result)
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
                    }) if *pool == stamp.pool && offer.as_deref() == stamp.offer.as_ref() => {
                        backoff.map_or(FIRST_WAIT, |(_, wait)| wait * 2)
                    }
                    _ => FIRST_WAIT,
                };
                (Instant::now(), wait.min(LONGEST_WAIT))
            })
        };
        let (pool, offer) = (stamp.pool, stamp.offer.map(Box::new));
        memo.tried.insert(
            id,
            Tried::Settlement {
                pool,
                offer,
                backoff,
            },
        );
    }
}

impl Port {
    pub(super) async fn retry_held(&self) {
        self.retry_source_bindings().await;
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let custody = self.custody().await;
        let stamp = match &custody {
            Ok(custody) => self.stamp(custody, None).await.ok(),
            Err(_) => None,
        };
        let held = |id: &str| stamp.as_ref().is_some_and(|s| self.retried.holds(id, s));
        // `None` is custody with nothing to submit, remembered so it is not read again.
        let mut jobs: HashMap<_, _> = (pending.into_iter())
            .filter(|(id, _)| !held(id))
            .map(|(id, job)| (id, Some(job)))
            .collect();
        if let Ok((live, boot)) = custody {
            for input in live {
                let Ok(id) = input_id(&input.namespace, &input.ticket) else {
                    continue;
                };
                if held(&id) {
                    continue;
                }
                match self.saved_live(&input) {
                    Ok(Some(job)) => {
                        jobs.insert(id, Some(job));
                    }
                    Ok(None) => {
                        jobs.entry(id).or_insert(None);
                    }
                    Err(_) => {}
                }
            }
            if let Ok(history) = Registry::runtime() {
                for input in boot {
                    let (ns, t) = input.identity();
                    let Ok(id) = input_id(ns, t) else {
                        continue;
                    };
                    if held(&id) {
                        continue;
                    }
                    let Ok(input) = input.refreshed(&history) else {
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
                        Err(_) => {}
                    }
                }
            }
        }
        for (id, job) in jobs {
            let failures = db_failures(self.channel);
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
            if let Some(stamp) = &stamp {
                let mut stamp = stamp.clone();
                stamp.executed_live = executed;
                self.retried
                    .record((id, self.channel), stamp, &result, failures);
            } else {
                self.retried.forget(&id);
            }
        }
    }

    /// Read before the job runs, so a change made during the try is seen as a change.
    pub(super) async fn stamp(
        &self,
        (live, boot): &Custody,
        offer: Option<Offered>,
    ) -> Result<Stamp, String> {
        let epoch = RETRIES.get(&self.channel).map_or(0, |retry| retry.epoch);
        let mut registries = Vec::new();
        for history in registries_of(live, !boot.is_empty())? {
            registries.push(history.native_classification_revision()?);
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
        use crate::services::discord::inflight::{inflight_runtime_root, inflight_state_path};
        let row = match inflight_runtime_root() {
            Some(root) => {
                let path = inflight_state_path(&root, &ProviderKind::Claude, self.channel);
                match std::fs::metadata(path) {
                    Ok(meta) => Some(Fingerprint::of(&meta).map_err(|error| error.to_string())?),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                    Err(error) => return Err(error.to_string()),
                }
            }
            None => None,
        };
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
            // Each poll numbers its observation anew; only what it observed names a change.
            offer: offer.map(|(mut observed, mut current, index, origin)| {
                (observed.revision, current.revision) = (0, 0);
                (observed, current, index, origin)
            }),
        })
    }
}

/// Each registry the custody names once; boot custody lives in the runtime registry.
pub(super) fn registries_of(live: &[NativePrepared], boot: bool) -> Result<Vec<Registry>, String> {
    let mut histories: Vec<Registry> = Vec::new();
    for input in live {
        if !histories
            .iter()
            .any(|history| history.same_control_registry(&input.history))
        {
            histories.push(input.history.clone());
        }
    }
    if boot {
        let history = Registry::runtime()?;
        if !histories.iter().any(|h| h.same_control_registry(&history)) {
            histories.push(history);
        }
    }
    Ok(histories)
}
