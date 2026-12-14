use poise::serenity_prelude::ChannelId;
use std::sync::{Arc, Mutex};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, TryLockError};

pub const SESSION_TRANSITION_LOCK_WAIT_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionTransitionBusy;

/// The runtime whose channel transitions a lease stands for. A lease is told apart by the address
/// of its host, so only the runtime object itself implements this, never a pointer to one.
pub trait SessionTransitionHost {
    fn transition_locks(&self) -> &SessionTransitionLocks;
    fn transition_token_hash(&self) -> &str;
}

/// The exact channel lock held by a claim; a borrowed guard cannot release its caller's lock.
pub struct SessionTransitionLease<'a, S> {
    shared: &'a S,
    channel: ChannelId,
    hold: TransitionHold<'a>,
}

enum TransitionHold<'a> {
    Owned(SessionTransitionGuard),
    Borrowed(&'a SessionTransitionGuard),
}

impl<'a, S: SessionTransitionHost> SessionTransitionLease<'a, S> {
    pub fn try_acquire(shared: &'a S, channel: ChannelId) -> Result<Self, SessionTransitionBusy> {
        let guard = shared
            .transition_locks()
            .lock(channel)
            .try_lock_owned()
            .map_err(|_| SessionTransitionBusy)?;
        Ok(Self {
            shared,
            channel,
            hold: TransitionHold::Owned(guard),
        })
    }

    pub fn borrow(
        shared: &'a S,
        channel: ChannelId,
        guard: &'a SessionTransitionGuard,
    ) -> Result<Self, SessionTransitionBusy> {
        if !Arc::ptr_eq(&guard.lock, &shared.transition_locks().lock(channel)) {
            return Err(SessionTransitionBusy);
        }
        Ok(Self {
            shared,
            channel,
            hold: TransitionHold::Borrowed(guard),
        })
    }

    pub fn matches(&self, shared: &S, channel: ChannelId) -> bool {
        let guard = match &self.hold {
            TransitionHold::Owned(guard) => guard,
            TransitionHold::Borrowed(guard) => guard,
        };
        std::ptr::eq(self.shared, shared)
            && self.channel == channel
            && Arc::ptr_eq(&guard.lock, &shared.transition_locks().lock(channel))
    }
}

/// The channel's transition lock held for one unplaced-launch resolution, by the bot whose rows it
/// may resolve.
pub struct UnplacedLease {
    _guard: SessionTransitionGuard,
    token_hash: String,
    channel: ChannelId,
}

impl UnplacedLease {
    /// Waits as long as any transition claim does.
    pub async fn acquire<S: SessionTransitionHost>(
        shared: &S,
        channel: ChannelId,
    ) -> Result<Self, SessionTransitionBusy> {
        let guard = shared.transition_locks().acquire(channel).await?;
        Ok(Self::held(shared, channel, guard))
    }

    pub fn try_acquire<S: SessionTransitionHost>(
        shared: &S,
        channel: ChannelId,
    ) -> Result<Self, SessionTransitionBusy> {
        let guard = shared
            .transition_locks()
            .lock(channel)
            .try_lock_owned()
            .map_err(|_| SessionTransitionBusy)?;
        Ok(Self::held(shared, channel, guard))
    }

    fn held<S: SessionTransitionHost>(
        shared: &S,
        channel: ChannelId,
        guard: SessionTransitionGuard,
    ) -> Self {
        Self {
            _guard: guard,
            token_hash: shared.transition_token_hash().to_owned(),
            channel,
        }
    }

    /// Whether the row `owner` names is this bot's row of this channel.
    pub(crate) fn covers(
        &self,
        owner: &crate::db::dispatched_sessions::hosted_execution::HostedOwner,
    ) -> bool {
        owner.discord_token_hash == self.token_hash && owner.channel_id == self.channel.to_string()
    }
}

type ReleaseHooks = std::collections::HashMap<ChannelId, Box<dyn FnOnce() + Send>>;

#[derive(Default)]
pub struct SessionTransitionLock {
    inner: Arc<AsyncMutex<()>>,
    wakes: Mutex<ReleaseHooks>,
}

pub struct SessionTransitionGuard {
    guard: Option<OwnedMutexGuard<()>>,
    lock: Arc<SessionTransitionLock>,
}

impl std::fmt::Debug for SessionTransitionGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionTransitionGuard")
    }
}

impl Drop for SessionTransitionGuard {
    fn drop(&mut self) {
        drop(self.guard.take());
        self.lock.wake_released();
    }
}

struct CancelledAcquire(Option<Arc<SessionTransitionLock>>);

impl Drop for CancelledAcquire {
    fn drop(&mut self) {
        if let Some(lock) = self.0.take()
            && let Ok(probe) = lock.inner.try_lock()
        {
            drop(probe);
            lock.wake_released();
        }
    }
}

impl SessionTransitionLock {
    fn wake_released(&self) {
        let wakes = std::mem::take(&mut *self.wakes.lock().unwrap_or_else(|e| e.into_inner()));
        for wake in wakes.into_values() {
            wake();
        }
    }

    pub fn try_lock(self: &Arc<Self>) -> Result<SessionTransitionGuard, TryLockError> {
        self.clone().try_lock_owned()
    }

    pub fn try_lock_owned(self: Arc<Self>) -> Result<SessionTransitionGuard, TryLockError> {
        let guard = self.inner.clone().try_lock_owned()?;
        Ok(SessionTransitionGuard {
            guard: Some(guard),
            lock: self,
        })
    }

    pub async fn lock_owned(self: Arc<Self>) -> SessionTransitionGuard {
        let mut transition = CancelledAcquire(Some(self.clone()));
        let guard = self.inner.clone().lock_owned().await;
        transition.0 = None;
        SessionTransitionGuard {
            guard: Some(guard),
            lock: self,
        }
    }

    pub fn after_release(&self, channel: ChannelId, wake: impl FnOnce() + Send + 'static) {
        let mut wakes = self.wakes.lock().unwrap_or_else(|e| e.into_inner());
        match self.inner.try_lock() {
            Err(_) => {
                wakes.insert(channel, Box::new(wake));
            }
            Ok(free) => {
                drop(free);
                drop(wakes);
                wake();
            }
        }
    }
}

/// One runtime's channel transition locks. An entry is a `Weak`: the lock lives while a guard or a
/// handle holds it, and dead entries are pruned when a new channel is inserted.
#[derive(Default)]
pub struct SessionTransitionLocks(
    dashmap::DashMap<ChannelId, std::sync::Weak<SessionTransitionLock>>,
);

impl SessionTransitionLocks {
    pub fn lock(&self, channel_id: ChannelId) -> Arc<SessionTransitionLock> {
        if let Some(lock) = self.0.get(&channel_id).and_then(|lock| lock.upgrade()) {
            return lock;
        }
        let lock = Arc::new(SessionTransitionLock::default());
        match self.0.entry(channel_id) {
            dashmap::mapref::entry::Entry::Occupied(mut entry) => {
                if let Some(existing) = entry.get().upgrade() {
                    existing
                } else {
                    entry.insert(Arc::downgrade(&lock));
                    lock
                }
            }
            dashmap::mapref::entry::Entry::Vacant(entry) => {
                entry.insert(Arc::downgrade(&lock));
                // Prune only on registry growth. The common existing-channel path
                // above remains O(1), while dead Weak entries are still bounded by
                // subsequent vacant insertions.
                self.0.retain(|_, candidate| candidate.strong_count() > 0);
                lock
            }
        }
    }

    pub async fn acquire(
        &self,
        channel_id: ChannelId,
    ) -> Result<SessionTransitionGuard, SessionTransitionBusy> {
        tokio::time::timeout(
            SESSION_TRANSITION_LOCK_WAIT_TIMEOUT,
            self.lock(channel_id).lock_owned(),
        )
        .await
        .map_err(|_| SessionTransitionBusy)
    }

    /// Whether the registry still carries an entry for `channel_id`, live or dead.
    #[cfg(any(test, feature = "test-support"))]
    pub fn has_entry(&self, channel_id: ChannelId) -> bool {
        self.0.contains_key(&channel_id)
    }
}

#[cfg(test)]
mod host_tests;
#[cfg(test)]
mod registry_tests;
