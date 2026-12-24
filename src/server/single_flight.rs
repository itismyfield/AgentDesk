use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::Mutex as AsyncMutex;

#[derive(Default)]
pub(in crate::server) struct KeyedLocks {
    locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
}

impl KeyedLocks {
    pub(in crate::server) fn lock_for(&self, key: &str) -> Arc<AsyncMutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
        locks.retain(|held, lock| held == key || Arc::strong_count(lock) > 1);
        Arc::clone(locks.entry(key.to_string()).or_default())
    }

    pub(in crate::server) async fn run_detached<T, Work>(
        &self,
        key: &str,
        work: Work,
    ) -> Result<T, tokio::task::JoinError>
    where
        T: Send + 'static,
        Work: Future<Output = T> + Send + 'static,
    {
        let lock = self.lock_for(key);
        tokio::spawn(async move {
            let _guard = lock.lock().await;
            work.await
        })
        .await
    }

    pub(in crate::server) fn spawn_if_idle<Work>(&self, key: &str, work: Work)
    where
        Work: Future<Output = ()> + Send + 'static,
    {
        let Ok(guard) = self.lock_for(key).try_lock_owned() else {
            return;
        };
        tokio::spawn(async move {
            let _guard = guard;
            work.await
        });
    }
}
