use poise::serenity_prelude::ChannelId;
use std::sync::{Arc, Mutex};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, TryLockError};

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

impl SessionTransitionGuard {
    pub(crate) fn belongs_to(&self, lock: &Arc<SessionTransitionLock>) -> bool {
        Arc::ptr_eq(&self.lock, lock)
    }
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
