//! Samples registry lock ownership without waiting for the owner.
use super::native::Ticket;
use dashmap::{DashMap, try_result::TryResult};
use serde_json::Value;
use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::panic::Location;
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::Instant;

type Site = &'static Location<'static>;
const NS_PER_MS: u64 = 1_000_000;
static START: LazyLock<Instant> = LazyLock::new(Instant::now);
static LOGS: LazyLock<DashMap<LogKey, LogCount>> = LazyLock::new(DashMap::new);

fn now_ns() -> u64 {
    START.elapsed().as_nanos() as u64 + 1
}

#[derive(Default)]
struct Owner {
    site: AtomicPtr<Location<'static>>,
    since: AtomicU64,
}

impl Owner {
    #[cfg(unix)]
    fn sample(&self) -> Option<(Site, u64)> {
        let since = self.since.load(SeqCst);
        let site = self.site.load(SeqCst);
        if since == 0 || site.is_null() || self.since.load(SeqCst) != since {
            return None;
        }
        // SAFETY: Publishing a nonzero start follows storing a static Location. It never moves.
        Some((
            unsafe { &*site },
            now_ns().saturating_sub(since) / NS_PER_MS,
        ))
    }
}

pub(super) struct Locks {
    cache: Owner,
    history: Arc<Owner>,
    publication: Owner,
}

impl Locks {
    pub(super) fn new(path: &std::path::Path) -> Self {
        LazyLock::force(&START);
        LazyLock::force(&LOGS);
        static HISTORY: LazyLock<Mutex<HashMap<std::path::PathBuf, Weak<Owner>>>> =
            LazyLock::new(Mutex::default);
        let mut files = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        let path = path.with_extension("lock");
        let history = files.get(&path).and_then(Weak::upgrade).unwrap_or_else(|| {
            files.retain(|_, owner| owner.strong_count() != 0);
            let owner = Arc::new(Owner::default());
            files.insert(path, Arc::downgrade(&owner));
            owner
        });
        Self {
            cache: Owner::default(),
            history,
            publication: Owner::default(),
        }
    }

    #[track_caller]
    pub(super) fn observe<'a>(&'a self, key: Option<Key<'a>>) -> Observation<'a> {
        let caller = Location::caller();
        Observation {
            cache: Lock::new("cache", &self.cache, caller),
            history: Lock::new("history", &self.history, caller),
            publication: Lock::new("publication", &self.publication, caller),
            key,
        }
    }
}

pub(super) struct Key<'a> {
    pub(super) ticket: Option<&'a Ticket>,
    pub(super) attempt: &'a Value,
}

impl<'a> From<&'a Ticket> for Key<'a> {
    fn from(ticket: &'a Ticket) -> Self {
        Self {
            ticket: Some(ticket),
            attempt: &ticket.key,
        }
    }
}

pub(super) struct Observation<'a> {
    pub(super) cache: Lock<'a>,
    pub(super) history: Lock<'a>,
    pub(super) publication: Lock<'a>,
    key: Option<Key<'a>>,
}

impl Drop for Observation<'_> {
    fn drop(&mut self) {
        // This scope outlives all three underlying guards.
        for lock in [&self.cache, &self.history, &self.publication] {
            lock.report(self.key.as_ref());
        }
        let holder = self.cache.caller;
        if let Some(held_ms) = self.cache.held_ms
            && let Some(count) = report_count(("held", holder, None))
        {
            tracing::warn!(%holder, held_ms, history_held_ms = self.history.held_ms,
                publication_held_ms = self.publication.held_ms, count, "native control lock held");
        }
    }
}

pub(super) struct Lock<'a> {
    name: &'static str,
    owner: &'a Owner,
    caller: Site,
    held_ms: Option<u64>,
    refusal: Option<(&'static str, Option<(Site, u64)>)>,
}

impl<'a> Lock<'a> {
    fn new(name: &'static str, owner: &'a Owner, caller: Site) -> Self {
        Self {
            name,
            owner,
            caller,
            held_ms: None,
            refusal: None,
        }
    }

    pub(super) fn hold<G>(&mut self, guard: G) -> Guard<'_, 'a, G> {
        let since = now_ns();
        self.owner
            .site
            .store(ptr::from_ref(self.caller).cast_mut(), SeqCst);
        self.owner.since.store(since, SeqCst);
        Guard {
            guard,
            lock: self,
            since,
        }
    }

    #[cfg(unix)]
    pub(super) fn busy(&mut self, reason: &'static str) -> String {
        self.refusal = Some((reason, self.owner.sample()));
        reason.into()
    }

    fn report(&self, key: Option<&Key<'_>>) {
        let lock = self.name;
        let caller = self.caller;
        let Some((reason, sample)) = self.refusal else {
            return;
        };
        let holder = sample.map(|(site, _)| site);
        if let Some(count) = report_count((reason, caller, holder)) {
            let ticket = key.and_then(|key| key.ticket);
            let episode = ticket.and_then(|ticket| ticket.owning_episode.as_ref());
            let channel_id = ticket.map(|ticket| ticket.channel_id);
            let user_msg_id = episode
                .map(|e| e.user_message_id)
                .or_else(|| key.and_then(|key| key.attempt["identity"]["primary"].as_u64()));
            let turn_nonce = episode.map(|e| e.turn_nonce.as_str());
            let holder = holder.map_or_else(|| "unobserved".to_owned(), ToString::to_string);
            let held_ms = sample.map(|(_, ms)| ms);
            tracing::warn!(lock, reason, %caller, %holder, held_ms, channel_id, user_msg_id, turn_nonce, count, "native control lock busy");
        }
    }
}

pub(super) struct Guard<'a, 'b, G> {
    guard: G,
    lock: &'a mut Lock<'b>,
    since: u64,
}

impl<G: Deref> Deref for Guard<'_, '_, G> {
    type Target = G::Target;

    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl<G: DerefMut> DerefMut for Guard<'_, '_, G> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl<G> Drop for Guard<'_, '_, G> {
    fn drop(&mut self) {
        let held_ns = now_ns().saturating_sub(self.since);
        self.lock.owner.since.store(0, SeqCst);
        self.lock.owner.site.store(ptr::null_mut(), SeqCst);
        self.lock.held_ms = (held_ns > 200 * NS_PER_MS).then_some(held_ns / NS_PER_MS);
    }
}

type LogKey = (&'static str, Site, Option<Site>);

#[derive(Default)]
struct LogCount {
    next_ms: AtomicU64,
    count: AtomicU64,
}

impl LogCount {
    fn record(&self) -> Option<u64> {
        self.count.fetch_add(1, SeqCst);
        let now = now_ns() / NS_PER_MS;
        let next = self.next_ms.load(SeqCst);
        (now >= next
            && self
                .next_ms
                .compare_exchange(next, now + 60_000, SeqCst, SeqCst)
                .is_ok())
        .then(|| self.count.swap(0, SeqCst))
    }
}

fn report_count(key: LogKey) -> Option<u64> {
    match LOGS.try_get(&key) {
        TryResult::Present(bucket) => bucket.record(),
        TryResult::Absent => LOGS.try_entry(key)?.or_default().record(),
        TryResult::Locked => None,
    }
}
