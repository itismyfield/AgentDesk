use poise::serenity_prelude::ChannelId;
use std::num::NonZeroU64;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct DeliveryLeaseKey {
    pub(in crate::services) channel_id: ChannelId,
    pub generation: u64,
    pub user_msg_id: u64,
    turn_started_at: Option<String>,
    turn_start_offset: Option<u64>,
}

impl DeliveryLeaseKey {
    #[track_caller]
    pub fn new(
        channel_id: ChannelId,
        generation: u64,
        user_msg_id: u64,
        turn_started_at: Option<&str>,
        turn_start_offset: Option<u64>,
    ) -> Self {
        Self::new_for_site(
            channel_id,
            generation,
            user_msg_id,
            turn_started_at,
            turn_start_offset,
            "delivery_lease_key",
        )
    }

    #[track_caller]
    pub fn new_for_site(
        channel_id: ChannelId,
        generation: u64,
        user_msg_id: u64,
        turn_started_at: Option<&str>,
        turn_start_offset: Option<u64>,
        site: &'static str,
    ) -> Self {
        Self::new_for_site_with_fallback_offset(
            channel_id,
            generation,
            user_msg_id,
            turn_started_at,
            turn_start_offset,
            None,
            site,
        )
    }

    #[track_caller]
    pub fn new_for_site_with_fallback_offset(
        channel_id: ChannelId,
        generation: u64,
        user_msg_id: u64,
        turn_started_at: Option<&str>,
        turn_start_offset: Option<u64>,
        fallback_turn_start_offset: Option<u64>,
        site: &'static str,
    ) -> Self {
        if user_msg_id == 0 {
            let started_at = turn_started_at
                .map(str::trim)
                .filter(|value| !value.is_empty());
            if let (Some(started_at), Some(start_offset)) = (started_at, turn_start_offset) {
                return Self {
                    channel_id,
                    generation,
                    user_msg_id,
                    turn_started_at: Some(started_at.to_string()),
                    turn_start_offset: Some(start_offset),
                };
            }
            if started_at.is_none()
                && turn_start_offset.is_none()
                && let Some(start_offset) = fallback_turn_start_offset
            {
                return Self {
                    channel_id,
                    generation,
                    user_msg_id,
                    turn_started_at: None,
                    turn_start_offset: Some(start_offset),
                };
            }

            let caller = std::panic::Location::caller();
            tracing::warn!(
                channel_id = channel_id.get(),
                generation,
                delivery_lease_site = site,
                caller_file = caller.file(),
                caller_line = caller.line(),
                "delivery lease id-0 turn missing disambiguators; using degenerate legacy key"
            );

            return Self {
                channel_id,
                generation,
                user_msg_id,
                turn_started_at: None,
                turn_start_offset: None,
            };
        }

        Self {
            channel_id,
            generation,
            user_msg_id,
            turn_started_at: None,
            turn_start_offset: None,
        }
    }

    pub fn channel_id(&self) -> ChannelId {
        self.channel_id
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn is_degenerate_legacy(&self) -> bool {
        self.user_msg_id == 0 && self.turn_started_at.is_none() && self.turn_start_offset.is_none()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LeaseHolder {
    Watcher { instance_id: u64 },
    Sink,
    Bridge,
    OWriter { serial: u64 },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LeaseOutcome {
    Delivered,
    NotDelivered,
    Unknown,
}

#[derive(Debug)]
struct LeaseState {
    epoch: LeaseToken,
    holder: LeaseHolder,
    key: DeliveryLeaseKey,
    deadline_ms: u64,
    start: u64,
    end: u64,
    phase: LeasePhase,
}

#[derive(Clone, Copy, Debug)]
enum LeasePhase {
    Held,
    Settling,
    Committed(LeaseOutcome),
}

impl LeaseState {
    fn expired(&self, now_ms: u64) -> bool {
        matches!(self.phase, LeasePhase::Held) && now_ms >= self.deadline_ms
    }

    fn renew(&mut self, now_ms: u64, deadline_ms: u64) -> bool {
        if !matches!(self.phase, LeasePhase::Held) || self.expired(now_ms) {
            return false;
        }
        self.deadline_ms = self.deadline_ms.max(deadline_ms);
        true
    }

    fn commit(&mut self, now_ms: u64, outcome: LeaseOutcome) -> bool {
        if !matches!(self.phase, LeasePhase::Held) || self.expired(now_ms) {
            return false;
        }
        self.phase = LeasePhase::Committed(outcome);
        true
    }

    fn snapshot(&self) -> LeaseSnapshot {
        let Self {
            holder,
            key,
            start,
            end,
            deadline_ms,
            phase,
            ..
        } = self;
        match *phase {
            LeasePhase::Held | LeasePhase::Settling => LeaseSnapshot::Leased {
                holder: *holder,
                key: key.clone(),
                deadline_ms: *deadline_ms,
                start: *start,
                end: *end,
            },
            LeasePhase::Committed(outcome) => LeaseSnapshot::Committed {
                holder: *holder,
                key: key.clone(),
                start: *start,
                end: *end,
                outcome,
            },
        }
    }
}

pub struct DeliveryLeaseCell {
    channel_id: ChannelId,
    payload: std::sync::Mutex<DeliveryLeasePayload>,
    #[cfg(any(test, feature = "test-support"))]
    clock: Option<Arc<std::sync::atomic::AtomicU64>>,
}

#[derive(Debug)]
struct DeliveryLeasePayload {
    lease: Option<LeaseState>,
    watcher_reservation: Option<Arc<AtomicBool>>,
}

struct PayloadLockMarker;

struct SettlingLease<'a> {
    cell: &'a DeliveryLeaseCell,
    epoch: Option<LeaseToken>,
}

impl Drop for SettlingLease<'_> {
    fn drop(&mut self) {
        if let Some(epoch) = self.epoch {
            self.cell.mutate(epoch, |lease| {
                lease.phase = LeasePhase::Held;
                true
            });
        }
    }
}

#[derive(Clone, Debug)]
pub enum LeaseSnapshot {
    Unleased,
    Leased {
        holder: LeaseHolder,
        key: DeliveryLeaseKey,
        deadline_ms: u64,
        start: u64,
        end: u64,
    },
    Committed {
        holder: LeaseHolder,
        key: DeliveryLeaseKey,
        start: u64,
        end: u64,
        outcome: LeaseOutcome,
    },
}

impl PayloadLockMarker {
    fn enter() -> Self {
        PAYLOAD_LOCK_DEPTH.with(|depth| depth.set(depth.get() + 1));
        #[cfg(any(test, feature = "test-support"))]
        PAYLOAD_LOCK_ENTRIES.with(|entries| entries.set(entries.get() + 1));
        Self
    }
}

impl Drop for PayloadLockMarker {
    fn drop(&mut self) {
        PAYLOAD_LOCK_DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}

impl LeaseSnapshot {
    pub fn end_for(&self, expected: &DeliveryLeaseKey) -> Option<u64> {
        match self {
            Self::Leased { key, end, .. } | Self::Committed { key, end, .. } if key == expected => {
                Some(*end)
            }
            _ => None,
        }
    }
}

impl DeliveryLeaseCell {
    pub fn new(channel_id: ChannelId) -> Self {
        Self {
            channel_id,
            payload: std::sync::Mutex::new(DeliveryLeasePayload {
                lease: None,
                watcher_reservation: None,
            }),
            #[cfg(any(test, feature = "test-support"))]
            clock: None,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_clock_for_test(
        channel_id: ChannelId,
        clock: Arc<std::sync::atomic::AtomicU64>,
    ) -> Self {
        Self {
            clock: Some(clock),
            ..Self::new(channel_id)
        }
    }

    pub fn channel_id(&self) -> ChannelId {
        self.channel_id
    }

    fn now_ms(&self) -> u64 {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(clock) = &self.clock {
            return clock.load(std::sync::atomic::Ordering::Acquire);
        }
        lease_now_ms()
    }

    fn with_payload<T>(&self, act: impl FnOnce(&mut DeliveryLeasePayload) -> T) -> T {
        let mut guard = self
            .payload
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _payload_lock_marker = PayloadLockMarker::enter();
        act(&mut guard)
    }

    pub fn read(&self) -> LeaseSnapshot {
        self.with_live_state_locked(|snapshot| snapshot)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_state_locked<T>(&self, act: impl FnOnce(LeaseSnapshot) -> T) -> T {
        self.with_live_state_locked(act)
    }

    pub(super) fn with_live_state_locked<T>(&self, act: impl FnOnce(LeaseSnapshot) -> T) -> T {
        self.with_payload(|payload| {
            let snapshot = payload
                .lease
                .as_ref()
                .filter(|lease| !lease.expired(self.now_ms()))
                .map_or(LeaseSnapshot::Unleased, LeaseState::snapshot);
            act(snapshot)
        })
    }

    pub(in crate::services) fn install_watcher_reservation(
        &self,
        _registry_guard: &std::sync::MutexGuard<'static, ()>,
        cancel: Arc<AtomicBool>,
    ) {
        assert_payload_not_held();
        self.with_payload(|payload| payload.watcher_reservation = Some(cancel));
    }

    pub(in crate::services) fn clear_watcher_reservation(
        &self,
        _registry_guard: &std::sync::MutexGuard<'static, ()>,
        expected_cancel: &Arc<AtomicBool>,
    ) -> bool {
        assert_payload_not_held();
        self.with_payload(|payload| {
            let matches = payload
                .watcher_reservation
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, expected_cancel));
            if matches {
                payload.watcher_reservation = None;
            }
            matches
        })
    }

    pub fn watcher_reservation_matches(&self, expected_cancel: &Arc<AtomicBool>) -> bool {
        assert_payload_not_held();
        self.with_payload(|payload| {
            payload
                .watcher_reservation
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, expected_cancel))
        })
    }

    pub fn acquire(
        &self,
        key: DeliveryLeaseKey,
        holder: LeaseHolder,
        start: u64,
        end: u64,
        deadline_ms: u64,
    ) -> Option<LeaseToken> {
        self.with_payload(|payload| {
            let now_ms = self.now_ms();
            if key.channel_id != self.channel_id
                || deadline_ms <= now_ms
                || payload
                    .lease
                    .as_ref()
                    .is_some_and(|lease| !lease.expired(now_ms))
            {
                return None;
            }
            let epoch = LeaseToken::allocate();
            payload.lease = Some(LeaseState {
                epoch,
                holder,
                key,
                deadline_ms,
                start,
                end,
                phase: LeasePhase::Held,
            });
            Some(epoch)
        })
    }

    pub fn commit(&self, epoch: LeaseToken, outcome: LeaseOutcome) -> bool {
        self.mutate(epoch, |lease| lease.commit(self.now_ms(), outcome))
    }

    pub fn commit_after(
        &self,
        epoch: LeaseToken,
        effect: &mut dyn FnMut() -> LeaseOutcome,
    ) -> Option<LeaseOutcome> {
        if !self.mutate(epoch, |lease| {
            if !matches!(lease.phase, LeasePhase::Held) || lease.expired(self.now_ms()) {
                return false;
            }
            lease.phase = LeasePhase::Settling;
            true
        }) {
            return None;
        }
        let mut settling = SettlingLease {
            cell: self,
            epoch: Some(epoch),
        };
        let outcome = effect();
        self.mutate(epoch, |lease| {
            lease.phase = LeasePhase::Committed(outcome);
            true
        });
        settling.epoch = None;
        Some(outcome)
    }

    pub fn release(&self, epoch: LeaseToken) -> bool {
        self.remove(epoch, |_| true)
    }

    pub fn heartbeat(&self, epoch: LeaseToken, ttl_ms: u64) -> bool {
        self.mutate(epoch, |lease| {
            let now = self.now_ms();
            lease.renew(now, now.saturating_add(ttl_ms))
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn renew(&self, epoch: LeaseToken, deadline_ms: u64) -> bool {
        self.mutate(epoch, |lease| lease.renew(self.now_ms(), deadline_ms))
    }

    fn mutate(&self, epoch: LeaseToken, mutate: impl FnOnce(&mut LeaseState) -> bool) -> bool {
        self.with_payload(|payload| {
            payload
                .lease
                .as_mut()
                .filter(|lease| lease.epoch == epoch)
                .is_some_and(mutate)
        })
    }

    fn remove(&self, epoch: LeaseToken, predicate: impl FnOnce(&LeaseState) -> bool) -> bool {
        self.with_payload(|payload| {
            let matches = payload
                .lease
                .as_ref()
                .filter(|lease| {
                    lease.epoch == epoch && !matches!(lease.phase, LeasePhase::Settling)
                })
                .is_some_and(predicate);
            if matches {
                payload.lease = None;
            }
            matches
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn try_acquire(
        &self,
        key: DeliveryLeaseKey,
        holder: LeaseHolder,
        start: u64,
        end: u64,
        deadline_ms: u64,
    ) -> bool {
        self.acquire(key, holder, start, end, deadline_ms).is_some()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn expire_for_test(&self, epoch: LeaseToken) -> bool {
        self.mutate(epoch, |lease| {
            lease.deadline_ms = 0;
            true
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn reclaim_if_expired(&self, now_ms: u64) -> bool {
        self.with_payload(|payload| {
            if payload
                .lease
                .as_ref()
                .is_some_and(|lease| lease.expired(now_ms))
            {
                payload.lease = None;
                return true;
            }
            false
        })
    }
}

pub fn lease_now_ms() -> u64 {
    use std::sync::OnceLock;
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}

pub fn assert_payload_not_held() {
    debug_assert!(
        PAYLOAD_LOCK_DEPTH.with(|depth| depth.get() == 0),
        "tmux relay coord accessed while DeliveryLeaseCell payload is held"
    );
}

#[cfg(any(test, feature = "test-support"))]
pub fn payload_lock_entries_for_test() -> usize {
    PAYLOAD_LOCK_ENTRIES.with(std::cell::Cell::get)
}

thread_local! {
    static PAYLOAD_LOCK_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    #[cfg(any(test, feature = "test-support"))]
    static PAYLOAD_LOCK_ENTRIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeaseToken(NonZeroU64);

impl LeaseToken {
    fn allocate() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let epoch = NEXT
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |epoch| {
                epoch.checked_add(1)
            })
            .expect("lease epoch exhausted");
        Self(NonZeroU64::new(epoch).expect("lease epochs start at one"))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn next() -> Self {
        Self::allocate()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn issued_after_for_test(self, earlier: Self) -> bool {
        self.0 > earlier.0
    }
}

#[cfg(any(test, feature = "test-support"))]
use std::marker::PhantomData;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(any(test, feature = "test-support"))]
pub struct ConsumedCoordinate(NonZeroU64);

#[cfg(any(test, feature = "test-support"))]
impl ConsumedCoordinate {
    pub fn new(value: u64) -> Option<Self> {
        NonZeroU64::new(value).map(Self)
    }

    fn get(self) -> u64 {
        self.0.get()
    }
}

#[cfg(any(test, feature = "test-support"))]
pub struct Acquired;
#[cfg(any(test, feature = "test-support"))]
pub struct Committed;
#[cfg(any(test, feature = "test-support"))]
pub struct Released;

#[cfg(any(test, feature = "test-support"))]
pub trait GuardState {
    const RELEASE_ON_DROP: bool;
}
#[cfg(any(test, feature = "test-support"))]
impl GuardState for Acquired {
    const RELEASE_ON_DROP: bool = true;
}
#[cfg(any(test, feature = "test-support"))]
impl GuardState for Committed {
    const RELEASE_ON_DROP: bool = true;
}
#[cfg(any(test, feature = "test-support"))]
impl GuardState for Released {
    const RELEASE_ON_DROP: bool = false;
}

#[cfg(any(test, feature = "test-support"))]
pub struct PinnedLeaseCell<S: GuardState> {
    cell: Arc<DeliveryLeaseCell>,
    key: DeliveryLeaseKey,
    coordinate: ConsumedCoordinate,
    token: LeaseToken,
    armed: bool,
    state: PhantomData<S>,
}

#[cfg(any(test, feature = "test-support"))]
impl PinnedLeaseCell<Acquired> {
    pub fn acquire(
        cell: Arc<DeliveryLeaseCell>,
        key: DeliveryLeaseKey,
        coordinate: ConsumedCoordinate,
        deadline_ms: u64,
    ) -> Option<Self> {
        let offset = coordinate.get();
        let token = cell.acquire(key.clone(), LeaseHolder::Sink, offset, offset, deadline_ms)?;
        Some(Self {
            cell,
            key,
            coordinate,
            token,
            armed: true,
            state: PhantomData,
        })
    }

    pub fn renew(&self, deadline_ms: u64) -> bool {
        self.cell.renew_exact(
            &self.cell,
            &self.key,
            self.token,
            self.coordinate,
            deadline_ms,
        )
    }

    pub fn matches(&self) -> bool {
        self.cell
            .matches_exact(&self.cell, &self.key, self.token, self.coordinate)
    }

    pub fn commit(mut self, outcome: LeaseOutcome) -> Result<PinnedLeaseCell<Committed>, Self> {
        let key = self.key.clone();
        let coordinate = self.coordinate;
        let token = self.token;
        if !self
            .cell
            .commit_exact(&self.cell, &key, token, coordinate, outcome)
        {
            return Err(self);
        }
        let successor = PinnedLeaseCell {
            cell: Arc::clone(&self.cell),
            key: self.key.clone(),
            coordinate,
            token,
            armed: true,
            state: PhantomData,
        };
        self.armed = false;
        Ok(successor)
    }

    pub fn reclaim_if_expired(&self, now_ms: u64) -> bool {
        self.cell.reclaim_exact_if_expired(
            &self.cell,
            &self.key,
            self.token,
            self.coordinate,
            now_ms,
        )
    }

    pub fn release(mut self) -> Result<PinnedLeaseCell<Released>, Self> {
        if !self.release_owned_state() {
            return Err(self);
        }
        let successor = self.released_successor();
        self.armed = false;
        Ok(successor)
    }
}

#[cfg(any(test, feature = "test-support"))]
impl PinnedLeaseCell<Committed> {
    pub fn release(mut self) -> Result<PinnedLeaseCell<Released>, Self> {
        if !self.release_owned_state() {
            return Err(self);
        }
        let successor = self.released_successor();
        self.armed = false;
        Ok(successor)
    }
}

#[cfg(any(test, feature = "test-support"))]
impl<S: GuardState> PinnedLeaseCell<S> {
    pub fn key_for_tests(&self) -> &DeliveryLeaseKey {
        &self.key
    }
    pub fn token_for_tests(&self) -> LeaseToken {
        self.token
    }

    pub fn release_owned_state(&self) -> bool {
        self.cell
            .release_exact(&self.cell, &self.key, self.token, self.coordinate, |_| true)
    }

    fn released_successor(&self) -> PinnedLeaseCell<Released> {
        PinnedLeaseCell {
            cell: Arc::clone(&self.cell),
            key: self.key.clone(),
            coordinate: self.coordinate,
            token: self.token,
            armed: false,
            state: PhantomData,
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl<S: GuardState> Drop for PinnedLeaseCell<S> {
    fn drop(&mut self) {
        if self.armed && S::RELEASE_ON_DROP {
            self.release_owned_state();
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl DeliveryLeaseCell {
    pub fn commit_exact(
        &self,
        pinned: &Arc<Self>,
        key: &DeliveryLeaseKey,
        token: LeaseToken,
        coordinate: ConsumedCoordinate,
        outcome: LeaseOutcome,
    ) -> bool {
        self.exact_mutate(pinned, key, token, coordinate, |lease| {
            lease.commit(self.now_ms(), outcome)
        })
    }

    pub(in crate::services) fn matches_exact(
        &self,
        pinned: &Arc<Self>,
        key: &DeliveryLeaseKey,
        token: LeaseToken,
        coordinate: ConsumedCoordinate,
    ) -> bool {
        self.exact_mutate(pinned, key, token, coordinate, |lease| {
            !lease.expired(self.now_ms())
        })
    }

    pub fn renew_exact(
        &self,
        pinned: &Arc<Self>,
        key: &DeliveryLeaseKey,
        token: LeaseToken,
        coordinate: ConsumedCoordinate,
        deadline_ms: u64,
    ) -> bool {
        self.exact_mutate(pinned, key, token, coordinate, |lease| {
            lease.renew(self.now_ms(), deadline_ms)
        })
    }

    fn exact_mutate(
        &self,
        pinned: &Arc<Self>,
        key: &DeliveryLeaseKey,
        token: LeaseToken,
        coordinate: ConsumedCoordinate,
        mutate: impl FnOnce(&mut LeaseState) -> bool,
    ) -> bool {
        std::ptr::eq(self, Arc::as_ptr(pinned))
            && self.mutate(token, |lease| {
                exact_matches(lease, key, coordinate) && mutate(lease)
            })
    }

    pub fn reclaim_exact_if_expired(
        &self,
        pinned: &Arc<Self>,
        key: &DeliveryLeaseKey,
        token: LeaseToken,
        coordinate: ConsumedCoordinate,
        now_ms: u64,
    ) -> bool {
        self.release_exact(pinned, key, token, coordinate, |lease| {
            lease.expired(now_ms)
        })
    }

    pub fn release_exact_for_tests(
        &self,
        pinned: &Arc<Self>,
        key: &DeliveryLeaseKey,
        token: LeaseToken,
        coordinate: ConsumedCoordinate,
    ) -> bool {
        self.release_exact(pinned, key, token, coordinate, |_| true)
    }

    fn release_exact(
        &self,
        pinned: &Arc<Self>,
        key: &DeliveryLeaseKey,
        token: LeaseToken,
        coordinate: ConsumedCoordinate,
        predicate: impl FnOnce(&LeaseState) -> bool,
    ) -> bool {
        std::ptr::eq(self, Arc::as_ptr(pinned))
            && self.remove(token, |lease| {
                exact_matches(lease, key, coordinate) && predicate(lease)
            })
    }
}

#[cfg(any(test, feature = "test-support"))]
fn exact_matches(
    lease: &LeaseState,
    key: &DeliveryLeaseKey,
    coordinate: ConsumedCoordinate,
) -> bool {
    lease.holder == LeaseHolder::Sink
        && lease.key == *key
        && lease.start == coordinate.get()
        && lease.end == coordinate.get()
}
