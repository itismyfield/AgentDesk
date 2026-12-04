//! Whether this process may still adopt a selected channel into O. A state changes only under the
//! channel's own lock and is decided once from Pending or Deferred; it cancels or records an
//! adoption, never a delivery.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

#[cfg(any(test, feature = "test-support"))]
pub(crate) mod body_check;

use crate::services::tui_o::store::OStore;

mod child_run;
pub use child_run::LegacyRun;
mod first_turn;
pub use first_turn::{
    FirstAdmission, FirstPause, FirstProof, digest as first_prompt_digest,
    nonce_id as first_nonce_id,
};
mod send_stage;
pub use send_stage::SendStage;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Adoption {
    /// Undecided: a Legacy body or placement releases it, a first `init` commits it.
    Pending,
    /// The channel's store exists, so O owns its output.
    Committed,
    /// Store state is damaged or may be public unconfirmed: O keeps the output and holds it.
    Held,
    /// Legacy keeps an ordinary channel for this process; a verified late child can retry at a boundary.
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

/// Legacy body sends a candidate let through: `started` moves under the candidate lock as a body
/// claim passes, `finished` as that send's guard drops; `stages` follows each one in between.
#[derive(Debug, Default)]
struct LegacySends {
    started: AtomicU64,
    finished: AtomicU64,
    stages: send_stage::OpenSends,
    thread_body_fence: Mutex<()>,
}

/// A Legacy body send under way on its channel, held until its transport is done; `seq` is its
/// claim order on that channel.
#[derive(Debug)]
pub struct LegacySend {
    sends: Arc<LegacySends>,
    seq: u64,
}

impl LegacySend {
    /// Reports how far this send got. Only the drop finishes it, whatever stage it reached.
    pub(crate) fn reached(&self, stage: SendStage) {
        self.sends.stages.reach(self.seq, stage);
    }
}

impl Drop for LegacySend {
    fn drop(&mut self) {
        self.sends.stages.end(self.seq);
        self.sends.finished.fetch_add(1, Ordering::SeqCst);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ClaimReason {
    EmptySelection,
    NonMember,
    NoCandidate,
    PendingReleased,
    Released,
    Deferred,
    NoClaim,
    OwnedByO,
    OwnedHeld,
    IdentityHeld,
}

impl Adoption {
    pub(crate) fn claim_reason(self) -> ClaimReason {
        match self {
            Self::Pending => ClaimReason::PendingReleased,
            Self::Released => ClaimReason::Released,
            Self::Deferred => ClaimReason::Deferred,
            Self::Committed => ClaimReason::OwnedByO,
            Self::Held => ClaimReason::OwnedHeld,
        }
    }
}

/// A body claim's answer: whether O owns the channel and, when Legacy sends, that send.
#[derive(Debug)]
pub struct BodyClaimed {
    pub owned: bool,
    pub send: Option<LegacySend>,
    pub reason: ClaimReason,
}

/// A sends snapshot taken before reading the binding log; order is local to this candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TurnMark {
    #[cfg(any(test, feature = "test-support"))]
    pub sends: (u64, u64),
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) sends: (u64, u64),
    #[cfg(any(test, feature = "test-support"))]
    pub seq: u64,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) seq: u64,
    #[cfg(any(test, feature = "test-support"))]
    pub order: u64,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) order: u64,
}

/// A late reservation's floors from its first read: the deferred `baseline` (0 unless clean), and
/// `takeover_after` with the Legacy sends read before it, the floor a takeover judges from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LateBoundary {
    pub baseline: u64,
    #[cfg(any(test, feature = "test-support"))]
    pub takeover_after: u64,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) takeover_after: u64,
    pub(crate) sends: (u64, u64),
}

/// One selected channel's adoption and the lock every transition of it takes.
#[derive(Clone, Debug)]
pub struct Candidate {
    init_scope: Option<Arc<crate::services::session_host::surface_policy::InitScope>>,
    state: Arc<Mutex<Adoption>>,
    late_adoption_reason: Arc<Mutex<Option<&'static str>>>,
    sends: Arc<LegacySends>,
    /// Immutable boot origin, shared by every clone, distinct from ordinary Deferred retries.
    late_origin: bool,
    /// Fixed by the reservation's first host's first read and kept for every host that takes the
    /// reservation over.
    late_boundary: Arc<OnceLock<LateBoundary>>,
    child_run: Arc<Mutex<child_run::RunState>>,
    turn_mark: Arc<Mutex<Option<TurnMark>>>,
    baseline_order: Arc<AtomicU64>,
    first_turn: tokio::sync::watch::Sender<Option<first_turn::FirstTurn>>,
    first_pauses: Arc<AtomicU64>,
    /// A thread child's verified relationship, set once and read by its first init.
    child: Arc<OnceLock<crate::services::session_host::surface_policy::VerifiedSurface>>,
    /// Test builds: set when a claim released a pending adoption, cleared once a sink saw a body.
    #[cfg(any(test, feature = "test-support"))]
    bodiless: Arc<std::sync::atomic::AtomicBool>,
}

impl Candidate {
    #[cfg(test)]
    pub(crate) fn bound_init_scope(&self) -> bool {
        self.init_scope.is_some()
    }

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
            sends: Arc::default(),
            late_origin: false,
            late_boundary: Arc::default(),
            child_run: Arc::default(),
            turn_mark: Arc::default(),
            baseline_order: Arc::default(),
            first_turn: tokio::sync::watch::channel(None).0,
            first_pauses: Arc::default(),
            child: Arc::default(),
            #[cfg(any(test, feature = "test-support"))]
            bodiless: Arc::default(),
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

    /// Callers hold the adoption lock, so a body claim and its baseline have a fixed order.
    pub(crate) fn baseline_sends(&self) -> ((u64, u64), u64) {
        let order = self.baseline_order.fetch_add(1, Ordering::SeqCst) + 1;
        (self.sends(), order)
    }

    pub fn turn_mark(&self) -> Option<TurnMark> {
        *self
            .turn_mark
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Admission never waits for adoption; a failed log read leaves the host's baseline in use.
    #[cfg(any(test, feature = "test-support"))]
    pub fn mark_turn_admitted(
        &self,
        channel: u64,
        read_seq: impl FnOnce() -> Result<u64, String>,
    ) -> bool {
        let (sends, order) = {
            let state = self.lock();
            if *state != Adoption::Deferred || !self.late_origin {
                return false;
            }
            *self
                .turn_mark
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = None;
            self.baseline_sends()
        };
        // The log may bind a rollout during this read; that rollout is already behind the mark.
        let seq = match read_seq() {
            Ok(seq) => seq,
            Err(detail) => {
                tracing::warn!(channel, order, detail, "[tui_o] Codex turn mark discarded");
                return false;
            }
        };
        let state = self.lock();
        if *state != Adoption::Deferred || self.baseline_order.load(Ordering::SeqCst) != order {
            return false;
        }
        let mark = TurnMark { sends, seq, order };
        *self
            .turn_mark
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(mark);
        tracing::info!(channel, ?mark, "[tui_o] Codex fresh turn admitted");
        true
    }

    /// The late reservation's binding boundary, once fixed.
    pub fn late_boundary(&self) -> Option<LateBoundary> {
        self.child_retry_boundary()
            .or_else(|| self.late_boundary.get().copied())
    }

    /// Fixes the boundary `judge` returns unless one is fixed already, and returns the fixed one.
    pub(crate) fn fix_late_boundary(&self, judge: impl FnOnce() -> LateBoundary) -> LateBoundary {
        self.child_retry_boundary()
            .unwrap_or_else(|| *self.late_boundary.get_or_init(judge))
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
            child_boundary: self.child_boundary_epoch(),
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

    pub(in crate::services::tui_o) fn lock_thread_body(&self) -> MutexGuard<'_, ()> {
        self.sends
            .thread_body_fence
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn locked_for_test(&self) -> bool {
        matches!(
            self.state.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        )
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

    #[cfg(any(test, feature = "test-support"))]
    pub fn claim_for_test(&self, channel: u64) -> bool {
        self.claim(channel)
    }

    /// Whether O owns the channel for a placement, which carries no body; a pending adoption is
    /// released first. A placement is not a Legacy send, so it is not counted.
    pub(in crate::services) fn claim(&self, channel: u64) -> bool {
        self.take(channel).0.owned()
    }

    /// Whether O owns the channel for a body Legacy would otherwise send, releasing a pending
    /// adoption first; a Legacy send is counted under this lock until its guard drops.
    #[track_caller]
    pub fn claim_body(&self, channel: u64) -> BodyClaimed {
        self.claim_body_from(channel, std::panic::Location::caller())
    }

    pub(in crate::services::tui_o) fn claim_body_from(
        &self,
        channel: u64,
        origin: &'static std::panic::Location<'static>,
    ) -> BodyClaimed {
        let (state, reason) = self.take(channel);
        let owned = state.owned();
        let send = (!owned).then(|| {
            #[cfg(any(test, feature = "test-support"))]
            Self::before_legacy_started(channel);
            let seq = self.sends.started.fetch_add(1, Ordering::SeqCst) + 1;
            self.begin_body_send(seq, origin)
        });
        self.record_body_claim(channel, origin, owned, reason);
        drop(state);
        BodyClaimed {
            owned,
            send,
            reason,
        }
    }

    /// Why Legacy may post a routine process result here: O reads no process output, so a thread it
    /// adopted, parked or may still adopt stays open. A pending one is not released by it.
    pub(in crate::services::tui_o) fn process_body_reason(
        &self,
        state: Adoption,
    ) -> Option<ClaimReason> {
        let open = match state {
            Adoption::Committed => true,
            Adoption::Deferred => self.late_adopt_origin(),
            Adoption::Released => self.child_parked_in(state),
            Adoption::Pending | Adoption::Held => false,
        };
        open.then(|| state.claim_reason())
    }

    pub(in crate::services::tui_o) fn claim_process_body(
        &self,
        channel: u64,
        origin: &'static std::panic::Location<'static>,
    ) -> Option<BodyClaimed> {
        let state = self.lock();
        let reason = self.process_body_reason(*state)?;
        #[cfg(any(test, feature = "test-support"))]
        Self::before_legacy_started(channel);
        let seq = self.sends.started.fetch_add(1, Ordering::SeqCst) + 1;
        let send = self.begin_body_send(seq, origin);
        self.record_body_claim(channel, origin, false, reason);
        drop(state);
        Some(BodyClaimed {
            owned: false,
            send: Some(send),
            reason,
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    fn before_legacy_started(channel: u64) {
        crate::services::tui_o::writer::activation::test_hook::run(
            channel,
            crate::services::tui_o::writer::activation::test_hook::Step::BeforeLegacyStarted,
        )
        .expect("Legacy start hook");
    }

    fn begin_body_send(
        &self,
        seq: u64,
        origin: &'static std::panic::Location<'static>,
    ) -> LegacySend {
        self.sends.stages.begin(seq, origin);
        let sends = Arc::clone(&self.sends);
        LegacySend { sends, seq }
    }

    fn record_body_claim(
        &self,
        channel: u64,
        origin: &'static std::panic::Location<'static>,
        owned: bool,
        reason: ClaimReason,
    ) {
        let (started, finished) = self.sends();
        let (sent, settled) = self.sends.stages.counts();
        let mark = self.turn_mark();
        tracing::info!(channel, owned, started, finished, sent, settled, ?reason, %origin,
            mark_present = mark.is_some(), mark_order = mark.map(|m| m.order),
            mark_used = mark.is_some_and(|m| m.order == self.baseline_order.load(Ordering::SeqCst)),
            mark_seq = mark.map(|m| m.seq), mark_sends = ?mark.map(|m| m.sends),
            "[tui_o] body claim");
    }

    fn take(&self, channel: u64) -> (MutexGuard<'_, Adoption>, ClaimReason) {
        let mut state = self.lock();
        let reason = state.claim_reason();
        if *state == Adoption::Pending {
            *state = Adoption::Released;
            #[cfg(any(test, feature = "test-support"))]
            body_check::note_release(self);
            tracing::info!(channel, "[tui_o] Legacy took the channel before O adoption");
        }
        (state, reason)
    }

    /// Legacy body sends this channel started and finished so far; callers hold the state lock.
    pub fn sends(&self) -> (u64, u64) {
        let sends = &self.sends;
        let started = sends.started.load(Ordering::SeqCst);
        (started, sends.finished.load(Ordering::SeqCst))
    }

    /// For a stuck report: the send counters and the oldest open send's claim order, claiming
    /// caller, last reported stage and age.
    pub(crate) fn sends_report(&self) -> String {
        let (started, finished) = self.sends();
        let (sent, settled) = self.sends.stages.counts();
        let oldest = self.sends.stages.oldest();
        format!(
            "started={started} sent={sent} settled={settled} finished={finished} oldest_open={oldest}"
        )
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
    child_boundary: u64,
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
        if !matches!(*state, Adoption::Pending | Adoption::Deferred)
            || self.child_boundary != self.candidate.child_boundary_epoch()
        {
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
/// A readable `init` commits; unreadable, orphaned or era-only state holds; absent is pending.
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

#[cfg(test)]
#[path = "adoption/first_turn_tests.rs"]
mod first_turn_tests;
