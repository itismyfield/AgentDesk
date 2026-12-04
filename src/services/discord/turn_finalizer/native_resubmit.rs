//! A held native job is submitted again only once what it read has changed (#8385).
use super::*;
use crate::services::provider::{CancelToken, ProviderKind};
use std::time::SystemTime;

/// Failed database steps of native cleanup, per channel. A try during which its channel's count
/// moved may have met a saturated pool, so it waits only while the pool stays saturated.
static DB_FAILURES: std::sync::LazyLock<Mutex<HashMap<u64, u64>>> =
    std::sync::LazyLock::new(Default::default);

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

/// What a job was last tried against. A registry write, custody change, newly held job, turn
/// owner change, inflight row write or the pool freeing after a database failure makes it
/// differ. Nothing expires by time. A new port starts with no stamps.
#[derive(Clone, PartialEq)]
pub struct Stamp {
    registries: Vec<u64>,
    custody: Vec<(String, u64, Option<Same>)>,
    pending: Vec<String>,
    owner: Option<(Option<u64>, Option<String>, Option<Same>)>,
    row: Option<(u64, Option<SystemTime>)>,
    pool: Option<bool>,
    offer: Option<Offered>,
}

impl Stamp {
    /// A stamp naming only registry revision `registry` and whether the pool is free.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(registry: u64, pool: bool) -> Self {
        Self {
            registries: vec![registry],
            custody: Vec::new(),
            pending: Vec::new(),
            owner: None,
            row: None,
            pool: Some(pool),
            offer: None,
        }
    }

    /// The state every job of one poll shares; pool and offer may differ per entry.
    fn same_state(&self, other: &Self) -> bool {
        (self.registries == other.registries && self.custody == other.custody)
            && (self.pending == other.pending && self.owner == other.owner)
            && self.row == other.row
    }
}

#[derive(Default)]
pub struct Seen(Mutex<HashMap<String, Stamp>>);

impl Seen {
    /// True while `id` was last tried against this same stamp.
    pub fn holds(&self, id: &str, stamp: &Stamp) -> bool {
        let seen = self.0.lock().unwrap_or_else(|e| e.into_inner());
        eprintln!("HOLDDIAG present={} pool_now={:?} pool_then={:?} eq={}", seen.contains_key(id), stamp.pool, seen.get(id).map(|s| s.pool), seen.get(id).is_some_and(|s| s == stamp));
        seen.get(id).is_some_and(|seen| seen == stamp)
    }

    /// A finished job is forgotten. Any other result waits for its stamp to change; one that
    /// met a database failure since `failures` waits only while the pool is saturated.
    pub fn record(
        &self,
        (id, channel): (String, u64),
        mut stamp: Stamp,
        result: &Result<bool, String>,
        failures: u64,
    ) {
        let mut seen = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // An entry from another state would be tried again anyway, so it is dropped.
        seen.retain(|_, old| old.same_state(&stamp));
        eprintln!("RECDIAG ch={channel} id_len={} result={result:?} failures={failures}->{} pool={:?}", id.len(), db_failures(channel), stamp.pool);
        if result != &Ok(true) && db_failures(channel) != failures {
            stamp.pool = Some(false);
        }
        match result {
            Ok(true) => seen.remove(&id),
            _ => seen.insert(id, stamp),
        };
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
        // A connection could be taken without waiting; a refused notice retries when this turns.
        let pool = (self.shared.pg_pool.as_ref())
            .map(|pool| pool.num_idle() > 0 || pool.size() < pool.options().get_max_connections());
        Ok(Stamp {
            registries,
            custody,
            pending,
            owner,
            row,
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
