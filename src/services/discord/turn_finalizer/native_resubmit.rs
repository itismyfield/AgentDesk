//! Held native jobs retry when their inputs change or a transient failure backoff expires.
use super::*;
use crate::services::provider::{CancelToken, ProviderKind};
use std::time::{Duration, SystemTime};
use tokio::time::Instant;

/// Failed database steps of native cleanup, per channel. A try during which its channel's count
/// moved is held on a backoff, since nothing reports the database recovering.
static DB_FAILURES: std::sync::LazyLock<Mutex<HashMap<u64, u64>>> =
    std::sync::LazyLock::new(Default::default);

/// Database failures and nonblocking registry contention retry on a doubling backoff.
const FIRST_WAIT: Duration = Duration::from_secs(1);
const LONGEST_WAIT: Duration = Duration::from_secs(60);

/// Called where a channel's outbox write or terminal receipt commit fails.
pub fn note_db_failure(channel: u64) {
    let mut failures = DB_FAILURES.lock().unwrap_or_else(|e| e.into_inner());
    *failures.entry(channel).or_default() += 1;
}

/// Read before a try, then handed to [`Seen::record`] with its result.
pub fn db_failures(channel: u64) -> u64 {
    let failures = DB_FAILURES.lock().unwrap_or_else(|e| e.into_inner());
    failures.get(&channel).copied().unwrap_or(0)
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
    registries: Vec<u64>,
    custody: Vec<(String, u64, Option<Same>)>,
    pending: Vec<String>,
    owner: Option<(Option<u64>, Option<String>, Option<Same>)>,
    row: Option<(u64, Option<SystemTime>)>,
}

/// What a job was last tried against. A registry write, custody change, newly held job, turn
/// owner change, inflight row write or pool change makes it differ. A new port starts empty.
#[derive(Clone)]
pub struct Stamp {
    state: Arc<State>,
    pool: Option<bool>,
    offer: Option<Offered>,
}

impl Stamp {
    /// A stamp naming only registry revision `registry` and whether the pool is free.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(registry: u64, pool: bool) -> Self {
        let state = State {
            registries: vec![registry],
            custody: Vec::new(),
            pending: Vec::new(),
            owner: None,
            row: None,
        };
        Self {
            state: Arc::new(state),
            pool: Some(pool),
            offer: None,
        }
    }
}

/// One job's last try: what differed per job, and the backoff of a database failure.
struct Tried {
    pool: Option<bool>,
    offer: Option<Offered>,
    backoff: Option<(Instant, Duration)>,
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
pub struct Seen(Mutex<Memo>);

impl Seen {
    /// True while `id` was last tried against this same stamp and any backoff is still running.
    pub fn holds(&self, id: &str, stamp: &Stamp) -> bool {
        let mut memo = self.0.lock().unwrap_or_else(|e| e.into_inner());
        memo.same_state(&stamp.state)
            && memo.tried.get(id).is_some_and(|tried| {
                tried.pool == stamp.pool
                    && tried.offer == stamp.offer
                    && tried.backoff.is_none_or(|(at, wait)| at.elapsed() < wait)
            })
    }

    /// A finished job is forgotten. Any other result waits for its stamp to change; one that
    /// met a database failure or a busy registry lock also retries once its backoff runs out.
    pub fn record(
        &self,
        (id, channel): (String, u64),
        stamp: Stamp,
        result: &Result<bool, String>,
        failures: u64,
    ) {
        let mut memo = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !memo.same_state(&stamp.state) {
            memo.tried.clear();
            memo.state = Some(stamp.state.clone());
        }
        if result == &Ok(true) {
            memo.tried.remove(&id);
            return;
        }
        let retry = db_failures(channel) != failures
            || result
                .as_ref()
                .is_err_and(|error| Registry::is_native_control_busy(error));
        let backoff = retry.then(|| {
            let wait = match memo.tried.get(&id) {
                Some(tried) if tried.pool == stamp.pool && tried.offer == stamp.offer => {
                    tried.backoff.map_or(FIRST_WAIT, |(_, wait)| wait * 2)
                }
                _ => FIRST_WAIT,
            };
            (Instant::now(), wait.min(LONGEST_WAIT))
        });
        let (pool, offer) = (stamp.pool, stamp.offer);
        memo.tried.insert(
            id,
            Tried {
                pool,
                offer,
                backoff,
            },
        );
    }
}

impl Port {
    /// Read before the job runs, so a change made during the try is seen as a change.
    pub(super) async fn stamp(
        &self,
        (live, boot): &Custody,
        offer: Option<Offered>,
    ) -> Result<Stamp, String> {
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
        let row = crate::services::discord::inflight::inflight_runtime_root()
            .map(|root| {
                crate::services::discord::inflight::inflight_state_path(
                    &root,
                    &ProviderKind::Claude,
                    self.channel,
                )
            })
            .and_then(|path| std::fs::metadata(path).ok())
            .map(|meta| (meta.len(), meta.modified().ok()));
        // A connection could be taken without waiting.
        let pool = (self.shared.pg_pool.as_ref())
            .map(|pool| pool.num_idle() > 0 || pool.size() < pool.options().get_max_connections());
        let state = State {
            registries,
            custody,
            pending,
            owner,
            row,
        };
        Ok(Stamp {
            state: Arc::new(state),
            pool,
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

#[cfg(any(test, feature = "test-support"))]
static SUBMITS: std::sync::LazyLock<Mutex<HashMap<u64, usize>>> =
    std::sync::LazyLock::new(Default::default);

#[cfg(any(test, feature = "test-support"))]
pub(super) fn count_try(channel: u64) {
    *SUBMITS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(channel)
        .or_default() += 1;
}

/// How many times this channel's held jobs reached an offer or a submit.
#[cfg(any(test, feature = "test-support"))]
pub fn tries(channel: u64) -> usize {
    let submits = SUBMITS.lock().unwrap_or_else(|e| e.into_inner());
    submits.get(&channel).copied().unwrap_or(0)
}
