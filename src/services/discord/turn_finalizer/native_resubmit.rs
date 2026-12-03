//! A held native job is submitted again only once what it read has changed (#8385).
use super::*;
use crate::services::provider::{CancelToken, ProviderKind};
use std::time::SystemTime;

/// More remembered jobs than this are forgotten together, so each is tried once more.
const KEPT: usize = 256;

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
/// owner change, inflight row write or the outbox pool regaining a free connection makes it
/// differ. Nothing expires by time. A new port starts with no stamps.
#[derive(Clone, PartialEq)]
pub(super) struct Stamp {
    registries: Vec<u64>,
    custody: Vec<(String, u64, Option<Same>)>,
    pending: Vec<String>,
    owner: Option<(Option<u64>, Option<String>, Option<Same>)>,
    row: Option<(u64, Option<SystemTime>)>,
    pool: Option<bool>,
    offer: Option<Offered>,
}

#[derive(Default)]
pub(super) struct Seen(Mutex<HashMap<String, Stamp>>);

impl Seen {
    /// True while `id` was last tried against this same stamp.
    pub(super) fn holds(&self, id: &str, stamp: &Stamp) -> bool {
        let seen = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = seen.get(id) {
            eprintln!(
                "STAMPDIFF id={id} reg={} cust={} pend={} owner={} row={} pool={} offer={} regs={:?}->{:?}",
                old.registries != stamp.registries,
                old.custody != stamp.custody,
                old.pending != stamp.pending,
                old.owner != stamp.owner,
                old.row != stamp.row,
                old.pool != stamp.pool,
                old.offer != stamp.offer,
                old.registries,
                stamp.registries,
            );
            if let (Some(a), Some(b)) = (&old.offer, &stamp.offer) {
                eprintln!("STAMPOFFER obs={} cur={} idx={} origin={}", a.0 != b.0, a.1 != b.1, a.2 != b.2, a.3 != b.3);
                if a.1 != b.1 { eprintln!("STAMPCUR {:?}\n---\n{:?}", a.1, b.1); }
            }
        }
        seen.get(id).is_some_and(|seen| seen == stamp)
    }

    /// A finished job is forgotten. Any other result waits for its stamp to change.
    pub(super) fn record(&self, id: String, stamp: Stamp, result: &Result<bool, String>) {
        let mut seen = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if seen.len() >= KEPT {
            seen.clear();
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
            offer,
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
