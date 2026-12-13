use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

#[cfg(any(test, feature = "test-support"))]
pub(crate) mod body_check;

use crate::services::tui_o::store::OStore;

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
    ProcessBeforeInit,
    Released,
    NoClaim,
    OwnedByO,
    OwnedHeld,
    IdentityHeld,
}

impl Adoption {
    pub(crate) fn claim_reason(self) -> ClaimReason {
        match self {
            Self::Pending => ClaimReason::ProcessBeforeInit,
            Self::Released => ClaimReason::Released,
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

/// One selected channel's adoption and the lock every transition of it takes.
#[derive(Clone, Debug)]
pub struct Candidate {
    init_scope: Option<Arc<crate::services::session_host::surface_policy::InitScope>>,
    state: Arc<Mutex<Adoption>>,
    sends: Arc<LegacySends>,
    /// A thread child's verified relationship, set once and read by its first init.
    child: Arc<OnceLock<crate::services::session_host::surface_policy::VerifiedSurface>>,
    process_before_init: bool,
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
            sends: Arc::default(),
            child: Arc::default(),
            process_before_init: false,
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

    pub(crate) fn existing_child() -> Self {
        Self {
            process_before_init: true,
            ..Self::new(Adoption::Pending)
        }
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

    /// Why Legacy may post a routine process result here: O reads no process output, so a thread it
    /// adopted, parked or may still adopt stays open. A pending one is not released by it.
    pub(in crate::services::tui_o) fn process_body_reason(
        &self,
        state: Adoption,
    ) -> Option<ClaimReason> {
        let open = match state {
            Adoption::Committed => true,
            Adoption::Released => false,
            Adoption::Pending => self.process_before_init,
            Adoption::Held => false,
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
        tracing::info!(channel, owned, started, finished, sent, settled, ?reason, %origin,
            "[tui_o] body claim");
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
        let mut state = self.lock();
        if *state == Adoption::Pending {
            *state = Adoption::Released;
            tracing::info!(channel, "[tui_o] adoption released before the first init");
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
        true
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
                Ok(_) if !store.has_pane_artifacts(channel) => Adoption::Pending,
                _ => Adoption::Held,
            },
        };
        (channel, state)
    };
    channels.iter().map(judged).collect()
}

pub fn first_prompt_digest(prompt: &str) -> String {
    format!("sha256:{:x}", Sha256::digest(prompt.as_bytes()))
}

pub fn first_nonce_id(nonce: &str) -> [u8; 32] {
    Sha256::digest(nonce.as_bytes()).into()
}
