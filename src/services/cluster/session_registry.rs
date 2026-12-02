//! `SessionRegistry` — per-process source of truth for the set of currently
//! matched `(tmux session → channel/agent/provider)` bindings.
//!
//! Epic #2285 / E2 (issue #2344). Builds on the pure
//! [`super::session_matcher::MatchedChannel`] type (E1) and feeds into the
//! upcoming `WatcherSupervisor` (E3) and `StreamRelay` (E4) layers.
//!
//! ## Design constraints
//!
//! - **Single source of truth (per process)**: each dcserver process owns
//!   exactly one registry, exposed via [`global_session_registry`]. Discovery
//!   runs on every node (worker-local — tmux is host-scoped) and writes only
//!   to its own `instance_id` slice via [`SessionRegistry::reconcile_for_node`].
//!   Multiple readers (HTTP diagnostic endpoint, future supervisor) share the
//!   same in-memory state.
//! - **Lock-free reads**: the registry stores its state behind a `RwLock`
//!   so the supervisor / API readers do not block discovery.
//! - **Change notifications**: every registry mutation publishes a
//!   [`RegistryChange`] event on a `broadcast` channel. The `WatcherSupervisor`
//!   (E3) subscribes to this stream so it can spawn / shut down watchers in
//!   reaction to discovery results without polling. Lagging subscribers
//!   recover via [`SessionRegistry::list_matched`] (idempotent reconcile).
//!
//! No tmux / Discord / DB access lives here — discovery does all of that and
//! pushes results into the registry. This keeps the registry trivial to test.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock, RwLock};

use chrono::{DateTime, Utc};
use tokio::sync::broadcast;

use super::session_matcher::MatchedChannel;

/// Default capacity for the change-notification broadcast channel. Generous
/// enough that the `WatcherSupervisor` (E3) won't normally lag behind a single
/// discovery sweep, but bounded so a stuck consumer cannot exhaust memory —
/// `tokio::broadcast` drops the oldest events with a `Lagged` error, which the
/// consumer treats as "do a full reconcile via `list_matched`".
const CHANGE_CHANNEL_CAPACITY: usize = 256;

/// A single registry entry. Wraps the pure [`MatchedChannel`] with bookkeeping
/// metadata (when it first appeared, when it was last reconfirmed, which
/// cluster node owns the tmux server) so the supervisor / API can reason about
/// freshness and ownership without re-probing tmux.
///
/// `instance_id` is the cluster instance whose dcserver process observed this
/// session via its local `tmux list-sessions`. Discovery runs on every node
/// (worker-local) so the supervisor can match watcher placement to host —
/// tmux is host-scoped and a leader on machine A cannot drive a session on
/// machine B. The field is `Option<String>` only to keep legacy / test
/// fixtures simple; production callers always set it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredSession {
    pub matched: MatchedChannel,
    pub instance_id: Option<String>,
    /// First time this `(session_name, instance_id)` entered the registry.
    /// Stable across re-matches as long as the session keeps being matched.
    pub first_seen_at: DateTime<Utc>,
    /// Most recent time discovery confirmed this binding was still live.
    pub last_seen_at: DateTime<Utc>,
}

impl RegisteredSession {
    /// JSON projection for the `/api/cluster/sessions` diagnostic endpoint.
    /// `MatchedChannel` and `ProviderKind` are not `serde::Serialize`-derived
    /// upstream (provider is an enum with stringly-typed variants), so we hand-
    /// roll the projection here rather than coupling the matcher module to
    /// serde.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "matched": {
                "channel_id": self.matched.channel_id,
                "agent_id": self.matched.agent_id,
                "provider": self.matched.provider.as_str(),
                "expected_session_name": self.matched.expected_session_name,
                "expected_rollout_path": self.matched.expected_rollout_path,
            },
            "instance_id": self.instance_id,
            "first_seen_at": self.first_seen_at,
            "last_seen_at": self.last_seen_at,
        })
    }
}

/// Mutation events published on the registry's broadcast channel. The E3
/// supervisor will use these to know when to spawn or stop a watcher.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistryChange {
    /// A previously-unknown matched session appeared.
    Added(RegisteredSession),
    /// A known matched session was rebound (e.g. channel binding changed).
    /// Includes the new state; the supervisor should treat this as a watcher
    /// re-target rather than a fresh spawn.
    Updated(RegisteredSession),
    /// A previously-matched session is no longer present. The supervisor must
    /// gracefully shut down any watcher attached to it.
    Removed { session_name: String },
}

/// Thread-safe, in-process registry of matched sessions.
pub struct SessionRegistry {
    inner: RwLock<BTreeMap<String, RegisteredSession>>,
    changes: broadcast::Sender<RegistryChange>,
}

impl Default for SessionRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionRegistry {
    pub fn new() -> Self {
        let (tx, _rx) = broadcast::channel(CHANGE_CHANNEL_CAPACITY);
        Self {
            inner: RwLock::new(BTreeMap::new()),
            changes: tx,
        }
    }

    /// Subscribe to mutation events. Subscribers that fall behind by more than
    /// [`CHANGE_CHANNEL_CAPACITY`] events receive a `Lagged` error and must
    /// reconcile via [`Self::list_matched`].
    pub fn subscribe(&self) -> broadcast::Receiver<RegistryChange> {
        self.changes.subscribe()
    }

    /// Insert or update a matched session for the given node. Returns the
    /// change that was published (or `None` if the entry was identical and no
    /// event was sent — idempotent reconciles do not spam the broadcast
    /// channel).
    #[allow(dead_code)] // exercised only by #[cfg(test)] registry tests
    pub fn upsert(
        &self,
        matched: MatchedChannel,
        instance_id: Option<&str>,
    ) -> Option<RegistryChange> {
        self.upsert_at(matched, instance_id, Utc::now())
    }

    /// Test-friendly variant that lets the caller pin the timestamp.
    pub fn upsert_at(
        &self,
        matched: MatchedChannel,
        instance_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Option<RegistryChange> {
        let session_name = matched.expected_session_name.clone();
        let owned_instance = instance_id.map(|s| s.to_string());
        let mut guard = self.inner.write().expect("session registry write lock");
        let change = match guard.get(&session_name) {
            Some(existing)
                if existing.matched == matched && existing.instance_id == owned_instance =>
            {
                // Idempotent re-confirmation — only refresh `last_seen_at` so
                // staleness pruning has up-to-date data; no broadcast.
                let mut refreshed = existing.clone();
                refreshed.last_seen_at = now;
                guard.insert(session_name, refreshed);
                return None;
            }
            Some(existing) => {
                let updated = RegisteredSession {
                    matched: matched.clone(),
                    instance_id: owned_instance,
                    first_seen_at: existing.first_seen_at,
                    last_seen_at: now,
                };
                guard.insert(session_name.clone(), updated.clone());
                RegistryChange::Updated(updated)
            }
            None => {
                let added = RegisteredSession {
                    matched: matched.clone(),
                    instance_id: owned_instance,
                    first_seen_at: now,
                    last_seen_at: now,
                };
                guard.insert(session_name.clone(), added.clone());
                RegistryChange::Added(added)
            }
        };
        drop(guard);
        // Broadcast errors (no subscribers) are not fatal — the next subscriber
        // will reconcile via `list_matched`.
        let _ = self.changes.send(change.clone());
        Some(change)
    }

    /// Remove a session by name. Returns `Some(change)` iff the entry existed.
    pub fn remove(&self, session_name: &str) -> Option<RegistryChange> {
        let mut guard = self.inner.write().expect("session registry write lock");
        if guard.remove(session_name).is_some() {
            drop(guard);
            let change = RegistryChange::Removed {
                session_name: session_name.to_string(),
            };
            let _ = self.changes.send(change.clone());
            Some(change)
        } else {
            None
        }
    }

    /// Snapshot of all matched sessions, sorted by session name (BTreeMap key).
    /// Cheap clone — used by the supervisor for full reconcile and by the
    /// diagnostic endpoint.
    pub fn list_matched(&self) -> Vec<RegisteredSession> {
        self.inner
            .read()
            .expect("session registry read lock")
            .values()
            .cloned()
            .collect()
    }

    /// Single-entry lookup by tmux session name. Lock-cheap read.
    #[allow(dead_code)] // exercised only by #[cfg(test)] registry tests
    pub fn lookup(&self, session_name: &str) -> Option<RegisteredSession> {
        self.inner
            .read()
            .expect("session registry read lock")
            .get(session_name)
            .cloned()
    }

    pub fn len(&self) -> usize {
        self.inner.read().expect("session registry read lock").len()
    }

    #[allow(dead_code)] // pairs with len(); exercised only by #[cfg(test)] tests
    pub fn is_empty(&self) -> bool {
        self.inner
            .read()
            .expect("session registry read lock")
            .is_empty()
    }

    /// Replace the *node-scoped* slice of the registry with `current_matches`.
    /// Entries owned by `instance_id` that aren't in the set are removed;
    /// entries owned by other nodes are left untouched. This is crucial for
    /// multi-node clusters where every node runs its own discovery (tmux is
    /// host-local) and must not stomp on its peers' entries.
    ///
    /// `preserve_present` is the set of session names whose enumeration
    /// surfaced a *retryable* rejection (e.g. an empty pane_current_command
    /// that the matcher will re-evaluate next tick). These sessions are still
    /// physically present in tmux, so we must not remove them from the
    /// registry — that would falsely tell the supervisor to tear down a live
    /// watcher.
    ///
    /// Returns the ordered list of changes that were broadcast (handy for
    /// tests and for tracing).
    pub fn reconcile_for_node(
        &self,
        instance_id: Option<&str>,
        current_matches: Vec<MatchedChannel>,
        preserve_present: &[String],
    ) -> Vec<RegistryChange> {
        self.reconcile_for_node_at(instance_id, current_matches, preserve_present, Utc::now())
    }

    pub fn reconcile_for_node_at(
        &self,
        instance_id: Option<&str>,
        current_matches: Vec<MatchedChannel>,
        preserve_present: &[String],
        now: DateTime<Utc>,
    ) -> Vec<RegistryChange> {
        let owned_instance = instance_id.map(|s| s.to_string());
        // Collect names we expect to be present after reconcile.
        let mut keep: BTreeMap<String, MatchedChannel> = BTreeMap::new();
        for matched in current_matches {
            keep.insert(matched.expected_session_name.clone(), matched);
        }
        let preserve: std::collections::BTreeSet<&String> = preserve_present.iter().collect();

        let stale_for_this_node: Vec<String> = self
            .inner
            .read()
            .expect("session registry read lock")
            .iter()
            .filter_map(|(name, entry)| {
                if entry.instance_id == owned_instance
                    && !keep.contains_key(name)
                    && !preserve.contains(name)
                {
                    Some(name.clone())
                } else {
                    None
                }
            })
            .collect();

        let mut emitted = Vec::new();
        for name in stale_for_this_node {
            if let Some(change) = self.remove(&name) {
                emitted.push(change);
            }
        }
        for (_name, matched) in keep {
            if let Some(change) = self.upsert_at(matched, instance_id, now) {
                emitted.push(change);
            }
        }
        emitted
    }
}

impl std::fmt::Debug for SessionRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionRegistry")
            .field("len", &self.len())
            .field("subscribers", &self.changes.receiver_count())
            .finish()
    }
}

static GLOBAL_REGISTRY: OnceLock<Arc<SessionRegistry>> = OnceLock::new();

/// Returns the process-wide [`SessionRegistry`]. Lazily initialised on first
/// access so test binaries that never touch cluster discovery don't pay any
/// cost.
pub fn global_session_registry() -> Arc<SessionRegistry> {
    GLOBAL_REGISTRY
        .get_or_init(|| Arc::new(SessionRegistry::new()))
        .clone()
}
