//! Whether this process may still adopt a selected channel into O. A state changes only under the
//! channel's own lock and is decided once from Pending or Deferred; it cancels or records an
//! adoption, never a delivery.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use crate::services::tui_o::store::OStore;

mod first_turn;
pub use first_turn::FirstPause;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Adoption {
    Pending,
    /// The channel's store exists, so O owns its output.
    Committed,
    /// Store state is damaged or may be public unconfirmed: O keeps the output and holds it.
    Held,
    Released,
    /// Legacy keeps the channel while its writer host waits for a turn to close and retries;
    /// only that host sets or leaves it, and a Legacy body does not.
    Deferred,
}

impl Adoption {
    pub fn owned(self) -> bool {
        matches!(self, Self::Committed | Self::Held)
    }
}

/// One selected channel's adoption and the lock every transition of it takes.
#[derive(Clone, Debug)]
pub struct Candidate {
    init_scope: Option<Arc<crate::services::session_host::surface_policy::InitScope>>,
    state: Arc<Mutex<Adoption>>,
    late_adoption_reason: Arc<Mutex<Option<&'static str>>>,
    /// Immutable boot origin, shared by every clone, distinct from ordinary Deferred retries.
    late_origin: bool,
    /// Fixed by the reservation's first host's first read and kept for every host that takes the
    /// reservation over.
    late_boundary: Arc<OnceLock<u64>>,
    first_changes: tokio::sync::watch::Sender<()>,
    first_pauses: Arc<AtomicU64>,
    /// A thread child's verified relationship, set once and read by its first init.
    child: Arc<OnceLock<crate::services::session_host::surface_policy::VerifiedSurface>>,
}

impl Candidate {
    pub(crate) fn with_init_scope(
        mut self,
        scope: Arc<crate::services::session_host::surface_policy::InitScope>,
    ) -> Self {
        self.init_scope = Some(scope);
        self
    }

    pub(crate) fn init_scope(
        &self,
        channel: u64,
    ) -> Result<Arc<crate::services::session_host::surface_policy::InitScope>, String> {
        if let Some(scope) = &self.init_scope {
            return Ok(scope.clone());
        }
        #[cfg(any(test, feature = "test-support"))]
        {
            let scope = crate::services::tui_o::cutover::boot_snapshot()
                .map(|boot| boot.init_scope_view())
                .unwrap_or_else(|| {
                    Arc::new(
                        crate::services::session_host::surface_policy::InitScope::fixture(&[
                            channel,
                        ]),
                    )
                });
            Ok(scope)
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            let _ = channel;
            Err("writer init has no boot policy view".into())
        }
    }

    pub fn new(state: Adoption) -> Self {
        Self {
            init_scope: None,
            state: Arc::new(Mutex::new(state)),
            late_adoption_reason: Arc::default(),
            late_origin: false,
            late_boundary: Arc::default(),
            first_changes: tokio::sync::watch::channel(()).0,
            first_pauses: Arc::default(),
            child: Arc::default(),
        }
    }

    /// Records the child's verified relationship for every clone; false when another one is bound.
    pub(crate) fn bind_child(
        &self,
        surface: crate::services::session_host::surface_policy::VerifiedSurface,
    ) -> bool {
        *self.child.get_or_init(|| surface) == surface
    }

    pub(crate) fn child_surface(
        &self,
    ) -> Option<crate::services::session_host::surface_policy::VerifiedSurface> {
        self.child.get().copied()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn reserved_late_for_test() -> Self {
        Self::reserved_late()
    }

    pub(crate) fn reserved_late() -> Self {
        Self {
            late_origin: true,
            ..Self::new(Adoption::Deferred)
        }
    }

    pub fn late_adopt_origin(&self) -> bool {
        self.late_origin
    }

    /// Fixes the boundary `judge` returns unless one is fixed already, and returns the fixed one.
    pub(crate) fn fix_late_boundary(&self, judge: impl FnOnce() -> u64) -> u64 {
        *self.late_boundary.get_or_init(judge)
    }

    pub(crate) fn late_cleanup_guard(
        &self,
        channel: u64,
        runtime_root: Option<PathBuf>,
    ) -> Option<LateReservationGuard> {
        self.late_origin.then(|| LateReservationGuard {
            candidate: self.clone(),
            channel,
            runtime_root,
            keep: Arc::default(),
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn lock_for_test(&self) -> MutexGuard<'_, Adoption> {
        self.lock()
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, Adoption> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Read without deciding anything, for callers that carry no body.
    pub fn peek(&self) -> Adoption {
        *self.lock()
    }

    pub(crate) fn observe_late_adoption_reason(&self, reason: &'static str) {
        let state = self.lock();
        if *state == Adoption::Deferred {
            *self
                .late_adoption_reason
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(reason);
        }
    }

    /// The latest safe observation for this candidate while it remains unadopted.
    pub fn late_adoption_reason(&self) -> Option<&'static str> {
        let state = self.lock();
        if state.owned() {
            return None;
        }
        *self
            .late_adoption_reason
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(in crate::services) fn claim(&self, channel: u64) -> bool {
        let mut state = self.lock();
        if *state == Adoption::Pending {
            *state = Adoption::Released;
            tracing::info!(channel, "[tui_o] Legacy took the channel before O adoption");
        }
        state.owned()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn release_for_test(&self, channel: u64) {
        self.release(channel)
    }

    /// Leaves a pending or deferred adoption to Legacy for the rest of this process; a decided
    /// one is kept.
    pub(crate) fn release(&self, channel: u64) {
        let mut state = self.lock();
        if matches!(*state, Adoption::Pending | Adoption::Deferred) {
            *state = Adoption::Released;
            self.settle_first();
            tracing::info!(channel, "[tui_o] adoption released before the first init");
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn defer_for_test(&self, channel: u64) -> bool {
        self.defer(channel)
    }

    /// Leaves a pending adoption to Legacy until its host retries; true while it is deferred.
    pub(crate) fn defer(&self, channel: u64) -> bool {
        let mut state = self.lock();
        match *state {
            Adoption::Pending => {
                *state = Adoption::Deferred;
                tracing::info!(
                    channel,
                    "[tui_o] adoption deferred until Legacy's turn closes"
                );
                true
            }
            Adoption::Deferred => true,
            Adoption::Committed | Adoption::Held | Adoption::Released => false,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn confirm_store_for_test(&self) -> bool {
        self.confirm_store()
    }

    /// A recovered store commits the adoption, unless Legacy already took the channel.
    pub(crate) fn confirm_store(&self) -> bool {
        let mut state = self.lock();
        if *state == Adoption::Released {
            return false;
        }
        *state = Adoption::Committed;
        self.settle_first();
        true
    }
}

/// Owned by the sole claimed host before its future is spawned.
pub(crate) struct LateReservationGuard {
    candidate: Candidate,
    channel: u64,
    runtime_root: Option<PathBuf>,
    /// Set before a stop whose successor host takes the reservation over, so this one keeps it.
    keep: Arc<AtomicBool>,
}

impl LateReservationGuard {
    /// Leaves the reservation as it is when `keep` was set by the time the host ends.
    pub(crate) fn kept_by(mut self, keep: Arc<AtomicBool>) -> Self {
        self.keep = keep;
        self
    }
}

impl Drop for LateReservationGuard {
    fn drop(&mut self) {
        let kept = self.keep.load(Ordering::SeqCst);
        if kept {
            return;
        }
        let mut state = self.candidate.lock();
        if !matches!(*state, Adoption::Pending | Adoption::Deferred) {
            return;
        }
        let settled = self
            .runtime_root
            .as_deref()
            .and_then(OStore::existing)
            .map_or(Adoption::Released, |store| {
                crate::services::tui_o::writer::activation::settled(&store, self.channel)
            });
        *state = settled;
        self.candidate.settle_first();
        tracing::info!(channel = self.channel, adoption = ?*state, "[tui_o] late reservation settled after host exit");
    }
}

/// Where this node stands for the selected channels: only the O home hosts or adopts them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Site {
    Unassigned,
    #[default]
    Home,
    Foreign {
        home: String,
    },
}

/// `stored` over the selection and every channel the local store committed: an `init` entry or
/// an era member. The whole store is searched before the selection joins it.
pub(crate) fn stored_with_committed(
    runtime_root: Option<&Path>,
    selected: &BTreeSet<u64>,
) -> std::io::Result<BTreeMap<u64, Adoption>> {
    let committed = match runtime_root.and_then(OStore::existing) {
        Some(store) => {
            let mut committed = store.channels_with_init()?;
            if let Ok(Some(era)) = store.read_era() {
                committed.extend(era.initial_channels);
            }
            committed
        }
        None => BTreeSet::new(),
    };
    let channels = selected.union(&committed).copied().collect();
    Ok(stored(runtime_root, &channels))
}

/// The adoption each selected channel starts with, from the local store as it is on disk.
/// A readable `init` commits; unreadable, orphaned or era-only pane state holds.
pub fn stored(runtime_root: Option<&Path>, channels: &BTreeSet<u64>) -> BTreeMap<u64, Adoption> {
    let all = |state| channels.iter().map(|&channel| (channel, state)).collect();
    let Some(root) = runtime_root else {
        return all(Adoption::Held);
    };
    let Some(store) = OStore::existing(root) else {
        return all(Adoption::Pending);
    };
    let era = store.read_era();
    let judged = |&channel: &u64| {
        let state = match store.read_init(channel) {
            Ok(Some(_)) => Adoption::Committed,
            Err(_) => Adoption::Held,
            Ok(None) => match &era {
                Ok(Some(era)) if era.initial_channels.contains(&channel) => Adoption::Held,
                Ok(_) if !store.has_channel_dir(channel) => Adoption::Pending,
                _ => Adoption::Held,
            },
        };
        (channel, state)
    };
    channels.iter().map(judged).collect()
}
